# frozen_string_literal: true
require "securerandom"
require "digest"
require "json"
# CRuby-only runtime support for Rails migrations (`ActiveRecord::Migration[version]`),
# SQLite DDL helpers on `ActiveRecord::Connection`, `ActiveRecord::Base#values_at`,
# and ad-hoc migration model subclasses (`class MigrationX < ActiveRecord::Base;
# self.table_name = "xs"; end`) backed dynamically by `PRAGMA table_info`.
module ActiveRecord
  class IrreversibleMigration < StandardError; end unless const_defined?(:IrreversibleMigration)

  class Column
    def default
      defined?(@default) ? @default : nil
    end
  end

  class SchemaCache
    def columns_hash(table)
      ActiveRecord::Base.connection.columns_hash(table)
    end
  end

  class Connection
    NO_DEFAULT = Object.new.freeze
    IndexDefinition = Struct.new(:table, :name, :unique, :columns, :where, :orders, :using) unless const_defined?(:IndexDefinition)
    CheckConstraintDefinition = Struct.new(:table_name, :expression, :options) do
      def name
        options && options[:name]
      end
    end unless const_defined?(:CheckConstraintDefinition)

    def self.quote_identifier(name)
      "\"#{name.to_s.gsub('"', '""')}\""
    end

    def self.default_index_name(table, cols)
      base = "index_#{table}_on_#{cols.join("_and_")}"
      return base if base.bytesize <= 62
      digest = Digest::SHA256.hexdigest(base)[0, 10]
      prefix = "idx_on_#{cols.join("_")}"
      max_prefix = 62 - 1 - digest.bytesize
      prefix = prefix[0, max_prefix] if prefix.bytesize > max_prefix
      "#{prefix}_#{digest}"
    end

    def self.foreign_key_action_sql(action)
      case action&.to_sym
      when :cascade then "CASCADE"
      when :nullify then "SET NULL"
      when :restrict then "RESTRICT"
      else nil
      end
    end

    def self.foreign_key_action_sym(sql_action)
      case sql_action.to_s.upcase
      when "CASCADE" then :cascade
      when "SET NULL" then :nullify
      when "RESTRICT" then :restrict
      else nil
      end
    end

    def self.foreign_key_sql(to_table, column:, primary_key: nil, on_delete: nil, on_update: nil, name: nil)
      pk = (primary_key || "id").to_s
      clause = +""
      clause << "CONSTRAINT #{quote_identifier(name)} " if name
      clause << "FOREIGN KEY (#{quote_identifier(column)}) REFERENCES #{quote_identifier(to_table)} (#{quote_identifier(pk)})"
      if (del = foreign_key_action_sql(on_delete))
        clause << " ON DELETE #{del}"
      end
      if (upd = foreign_key_action_sql(on_update))
        clause << " ON UPDATE #{upd}"
      end
      clause
    end

    def self.sqlite_type_sql(type, limit: nil, precision: nil, scale: nil)
      case type.to_sym
      when :string then limit ? "varchar(#{limit})" : "varchar"
      when :text then limit ? "text(#{limit})" : "text"
      when :integer
        if limit == 8
          "bigint"
        elsif limit
          "integer(#{limit})"
        else
          "integer"
        end
      when :bigint then "bigint"
      when :float then "float"
      when :decimal
        if precision && scale
          "decimal(#{precision},#{scale})"
        elsif precision
          "decimal(#{precision})"
        else
          "decimal"
        end
      when :boolean then "boolean"
      when :datetime, :timestamp then "datetime"
      when :date then "date"
      when :time then "time"
      when :json, :jsonb then "json"
      # On SQLite too, where the declared type is all that says a TEXT value is hstore's.
      when :hstore then "hstore"
      when :binary then "blob"
      else type.to_s
      end
    end

    # The installed extensions as Rails names them, with the schema of one that is not in the current schema.
    # SQLite has none, and enabling one there does nothing, as in Rails.
    def extensions
      return [] unless postgresql_adapter?
      select_rows(
        "SELECT CASE WHEN n.nspname = current_schema() THEN e.extname ELSE n.nspname || '.' || e.extname END " \
        "FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace"
      ).map { |row| row[0].to_s }
    end

    def enable_extension(name, **_options)
      return nil unless postgresql_adapter?
      schema, extension = name.to_s.split(".").values_at(-2, -1)
      execute("CREATE EXTENSION IF NOT EXISTS #{Connection.quote_identifier(extension)}#{" SCHEMA #{schema}" if schema}")
      nil
    end

    def disable_extension(name, force: false)
      return nil unless postgresql_adapter?
      extension = name.to_s.split(".").last
      execute("DROP EXTENSION IF EXISTS #{Connection.quote_identifier(extension)}#{" CASCADE" if force == :cascade}")
      nil
    end

    def table_exists?(name)
      data_source_exists?(name)
    end

    def column_names(table)
      if postgresql_adapter?
        return select_rows(
          "SELECT a.attname FROM pg_catalog.pg_attribute a " \
          "JOIN pg_catalog.pg_class c ON a.attrelid = c.oid " \
          "JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid " \
          "WHERE #{pg_table_filter(table)} AND a.attnum > 0 AND NOT a.attisdropped " \
          "ORDER BY a.attnum"
        ).map { |row| row[0].to_s }
      end
      select_rows("PRAGMA table_info(#{quote(table.to_s)})").map { |row| row[1].to_s }
    end

    def column_exists?(table, column)
      column_names(table).include?(column.to_s)
    end

    def self.parse_column_default(raw)
      return nil if raw.nil?
      text = raw.to_s
      return nil if text.casecmp("NULL") == 0
      if text.length >= 2 && ((text.start_with?("'") && text.end_with?("'")) || (text.start_with?('"') && text.end_with?('"')))
        q = text[0]
        return text[1..-2].gsub(q + q, q)
      end
      text
    end

    def self.parse_pg_column_default(raw)
      return nil if raw.nil?
      text = raw.to_s.strip
      return nil if text.empty? || text.start_with?("nextval(") || text.match?(/\ANULL(?:::.*)?\z/i)
      if (m = text.match(/\A'((?:[^']|'')*)'(?:::[\w\s\[\]\."]+)?\z/))
        return m[1].gsub("''", "'")
      end
      if (m = text.match(/\A\(?(-?\d+(?:\.\d+)?)\)?(?:::[\w\s\[\]\."]+)?\z/))
        return m[1]
      end
      return "true" if text.match?(/\Atrue(?:::[\w\s\[\]\."]+)?\z/i)
      return "false" if text.match?(/\Afalse(?:::[\w\s\[\]\."]+)?\z/i)
      nil
    end

    # Adapter-agnostic `PRAGMA table_info`-shaped rows:
    # `[cid, name, sql_type, notnull_int, default_raw, pk_pos]`.
    def table_info_rows(table)
      table_str = table.to_s
      if postgresql_adapter?
        return select_rows(
          "SELECT a.attnum, a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), " \
          "a.attnotnull, pg_catalog.pg_get_expr(ad.adbin, ad.adrelid), " \
          "COALESCE(pg_catalog.array_position(pk.conkey, a.attnum), 0) " \
          "FROM pg_catalog.pg_attribute a " \
          "JOIN pg_catalog.pg_class c ON a.attrelid = c.oid " \
          "JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid " \
          "LEFT JOIN pg_catalog.pg_attrdef ad ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum " \
          "LEFT JOIN pg_catalog.pg_constraint pk ON pk.conrelid = c.oid AND pk.contype = 'p' " \
          "WHERE #{pg_table_filter(table_str)} AND a.attnum > 0 AND NOT a.attisdropped " \
          "ORDER BY a.attnum"
        ).map do |row|
          [row[0].to_i, row[1].to_s, row[2].to_s, pg_truthy?(row[3]) ? 1 : 0, row[4], row[5].to_i]
        end
      end
      select_rows("PRAGMA table_info(#{quote(table_str)})")
    end

    def schema_cache
      SchemaCache.new(self)
    end

    def columns(table)
      table_str = table.to_s
      if postgresql_adapter?
        return select_rows(
          "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull, pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) " \
          "FROM pg_catalog.pg_attribute a " \
          "JOIN pg_catalog.pg_class c ON a.attrelid = c.oid " \
          "JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid " \
          "LEFT JOIN pg_catalog.pg_attrdef ad ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum " \
          "WHERE #{pg_table_filter(table_str)} AND a.attnum > 0 AND NOT a.attisdropped " \
          "ORDER BY a.attnum"
        ).map do |row|
          col_name = row[0].to_s
          sql_type = row[1].to_s
          col = ActiveRecord::Column.new(col_name, sql_type, !pg_truthy?(row[2]))
          col.instance_variable_set(:@default, Connection.parse_pg_column_default(row[3]))
          col
        end
      end
      schema_types = schema_column_types_for_table(table_str)
      select_rows("PRAGMA table_info(#{quote(table_str)})").map do |row|
        col_name = row[1].to_s
        sql_type = row[2].to_s
        if sql_type.empty? || sql_type.casecmp?("TEXT")
          sym_type = schema_types[col_name.to_sym]
          sql_type = Connection.sqlite_type_sql(sym_type) if sym_type && sym_type != :text
        end
        col = ActiveRecord::Column.new(col_name, sql_type, row[3].to_i == 0)
        col.instance_variable_set(:@default, Connection.parse_column_default(row[4]))
        col
      end
    end

    def columns_hash(table)
      out = {}
      columns(table).each { |c| out[c.name] = c }
      out
    end

    def indexes(table)
      table_str = table.to_s
      if postgresql_adapter?
        rows = select_rows(
          "SELECT i.relname, ix.indisunique, am.amname, " \
          "pg_catalog.pg_get_expr(ix.indpred, ix.indrelid), " \
          "pg_catalog.pg_get_indexdef(ix.indexrelid), " \
          "pg_catalog.array_to_json(ARRAY(" \
          "SELECT COALESCE(a.attname, '') " \
          "FROM unnest(ix.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) " \
          "LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum " \
          "WHERE k.ord <= ix.indnkeyatts " \
          "ORDER BY k.ord))::text, " \
          "pg_catalog.array_to_json(ARRAY(" \
          "SELECT o.opt " \
          "FROM unnest(ix.indoption::int2[]) WITH ORDINALITY AS o(opt, ord) " \
          "WHERE o.ord <= ix.indnkeyatts " \
          "ORDER BY o.ord))::text " \
          "FROM pg_catalog.pg_index ix " \
          "JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid " \
          "JOIN pg_catalog.pg_class i ON i.oid = ix.indexrelid " \
          "JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace " \
          "JOIN pg_catalog.pg_am am ON am.oid = i.relam " \
          "WHERE #{pg_table_filter(table_str, 't', 'n')} AND NOT ix.indisprimary AND ix.indisvalid " \
          "ORDER BY i.relname"
        )
        return rows.map do |row|
          idx_name = row[0].to_s
          unique = pg_truthy?(row[1])
          using = row[2] ? row[2].to_sym : nil
          where_clause = row[3].nil? ? nil : row[3].to_s
          ddl = row[4].to_s
          col_names = row[5] ? JSON.parse(row[5].to_s) : []
          opt_ints = row[6] ? JSON.parse(row[6].to_s).map(&:to_i) : []
          has_expr = col_names.any?(&:empty?)
          cols = if has_expr
            extract_index_expression_from_ddl(ddl) || col_names.reject(&:empty?)
          else
            col_names
          end
          orders = {}
          unless has_expr
            col_names.each_with_index do |cname, idx|
              orders[cname] = :desc if (opt_ints[idx].to_i & 1) != 0
            end
            orders = :desc if !orders.empty? && orders.length == cols.length
          end
          IndexDefinition.new(table_str, idx_name, unique, cols, where_clause, orders, using)
        end
      end
      ddl_by_name = {}
      select_rows("SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = #{quote(table_str)} AND sql IS NOT NULL").each do |row|
        ddl_by_name[row[0].to_s] = row[1].to_s
      end
      select_rows("PRAGMA index_list(#{quote(table_str)})").filter_map do |row|
        idx_name = row[1].to_s
        next if idx_name.start_with?("sqlite_autoindex_")
        unique = row[2].to_i != 0
        infos = select_rows("PRAGMA index_info(#{quote(idx_name)})").sort_by { |info| info[0].to_i }
        ddl = ddl_by_name[idx_name].to_s
        where_clause = nil
        if (m = ddl.match(/\bWHERE\s+(.+)\z/im))
          where_clause = m[1].strip
        end
        cols = if infos.any? { |info| info[2].nil? }
          extract_index_expression_from_ddl(ddl) || infos.filter_map { |info| info[2]&.to_s }
        else
          infos.filter_map { |info| info[2]&.to_s }
        end
        orders = select_rows("PRAGMA index_xinfo(#{quote(idx_name)})").each_with_object({}) do |info, found|
          found[info[2].to_s] = :desc if info[3].to_i == 1 && info[5].to_i == 1 && !info[2].nil?
        end
        orders = :desc if !orders.empty? && orders.length == cols.length
        IndexDefinition.new(table_str, idx_name, unique, cols, where_clause, orders, nil)
      end
    end

    def add_foreign_key(from_table, to_table, column: nil, primary_key: nil, on_delete: nil, on_update: nil, name: nil, **_options)
      from_str = from_table.to_s
      to_str = to_table.to_s
      col = (column || "#{ActiveSupport::Inflector.singularize(to_str)}_id").to_s
      clause = Connection.foreign_key_sql(to_str, column: col, primary_key: primary_key, on_delete: on_delete, on_update: on_update, name: name)
      rebuild_sqlite_table_for_constraint(from_str, preserve_views: true) do |ddl|
        close_idx = ddl.rindex(")")
        raise ArgumentError, "Cannot parse CREATE TABLE SQL for #{from_str}" if close_idx.nil?
        "#{ddl[0...close_idx]}, #{clause}#{ddl[close_idx..]}"
      end
    end

    def remove_foreign_key(from_table, to_table = nil, column: nil, name: nil, **_options)
      from_str = from_table.to_s
      target_col = column ? column.to_s.downcase(:ascii) : nil
      target_to = to_table ? to_table.to_s.downcase(:ascii) : nil
      rebuild_sqlite_table_for_constraint(from_str, preserve_views: true) do |ddl|
        rewrite_ddl_items(ddl) do |items|
          items.reject do |item|
            m = item.match(/\A(?:CONSTRAINT\s+(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|(\w+))\s+)?FOREIGN\s+KEY\s*\(\s*(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))\s*\)\s+REFERENCES\s+(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))/i)
            next false unless m
            cname = unescape_ddl_identifier(m[1], m[2], m[3], m[4])&.downcase(:ascii)
            fk_col = unescape_ddl_identifier(m[5], m[6], m[7], m[8])&.downcase(:ascii)
            fk_to = unescape_ddl_identifier(m[9], m[10], m[11], m[12])&.downcase(:ascii)
            if name
              cname == name.to_s.downcase(:ascii)
            elsif target_col && target_to
              fk_col == target_col && fk_to == target_to
            elsif target_col
              fk_col == target_col
            elsif target_to
              fk_to == target_to
            else
              false
            end
          end
        end
      end
    end

    def check_constraints(table)
      table_str = table.to_s
      if postgresql_adapter?
        return select_rows(
          "SELECT con.conname, pg_catalog.pg_get_constraintdef(con.oid, true) " \
          "FROM pg_catalog.pg_constraint con " \
          "JOIN pg_catalog.pg_class c ON c.oid = con.conrelid " \
          "JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace " \
          "WHERE con.contype = 'c' AND #{pg_table_filter(table_str)} " \
          "ORDER BY con.conname"
        ).map do |row|
          raw = row[1].to_s.strip
          expr = raw.sub(/\ACHECK\s*\(/i, "").sub(/\)\z/, "").strip
          CheckConstraintDefinition.new(table_str, expr, { name: row[0].to_s })
        end
      end
      ddl = select_value("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = #{quote(table_str)}").to_s
      return [] if ddl.empty?
      extract_check_constraints_from_ddl(table_str, ddl)
    end

    def add_check_constraint(table, expression, name: nil, **_options)
      table_str = table.to_s
      clause = name ? "CONSTRAINT #{Connection.quote_identifier(name)} CHECK (#{expression})" : "CHECK (#{expression})"
      rebuild_sqlite_table_for_constraint(table_str) do |ddl|
        close_idx = ddl.rindex(")")
        raise ArgumentError, "Cannot parse CREATE TABLE SQL for #{table_str}" if close_idx.nil?
        "#{ddl[0...close_idx]}, #{clause}#{ddl[close_idx..]}"
      end
    end

    def remove_check_constraint(table, expression = nil, name: nil, **_options)
      table_str = table.to_s
      rebuild_sqlite_table_for_constraint(table_str) do |ddl|
        remove_check_constraint_from_ddl(ddl, expression: expression, name: name)
      end
    end

    def add_column(table, column, type, default: NO_DEFAULT, null: true, limit: nil, precision: nil, scale: nil, if_not_exists: false, **_options)
      return nil if if_not_exists && column_exists?(table, column)
      sql = +"ALTER TABLE #{Connection.quote_identifier(table)} ADD COLUMN #{Connection.quote_identifier(column)} #{Connection.sqlite_type_sql(type, limit: limit, precision: precision, scale: scale)}"
      unless default.equal?(NO_DEFAULT)
        sql << " DEFAULT " << quote_default_for_ddl(default, type)
      end
      sql << " NOT NULL" if null == false
      execute_ddl_in_slot(sql)
    end

    def change_column(table, column, type, default: NO_DEFAULT, null: :__unspecified, limit: nil, precision: nil, scale: nil, **_options)
      table_str = table.to_s
      col_str = column.to_s
      col_down = col_str.downcase(:ascii)
      new_type = Connection.sqlite_type_sql(type, limit: limit, precision: precision, scale: scale)
      rebuild_sqlite_table_for_constraint(table_str, preserve_views: true) do |ddl|
        rewrite_ddl_items(ddl) do |items|
          items.map do |item|
            m = item.match(/\A(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))\s+(.+)\z/m)
            next item unless m
            ident = unescape_ddl_identifier(m[1], m[2], m[3], m[4]).to_s.downcase(:ascii)
            next item unless ident == col_down
            rest = m[5]
            # Not kept where the call says nothing of them: Rails' SQLite adapter defines the column anew.
            constraints_tail = strip_top_level_not_null(strip_top_level_default_clause(strip_leading_sqlite_column_type(rest)))
            constraints_tail = "#{constraints_tail} DEFAULT #{quote_default_for_ddl(default, type)}" unless default.equal?(NO_DEFAULT) || default.nil?
            constraints_tail = "#{constraints_tail} NOT NULL" if null == false
            constraints_tail = constraints_tail.strip
            [Connection.quote_identifier(col_str), new_type, constraints_tail].reject(&:empty?).join(" ")
          end
        end
      end
    end

    SQLITE_COL_CONSTRAINT_KEYWORDS = %w[
      CONSTRAINT PRIMARY NOT NULL UNIQUE CHECK DEFAULT COLLATE REFERENCES GENERATED AS
    ].freeze

    def strip_leading_sqlite_column_type(rest)
      s = rest.to_s.lstrip
      pos = 0
      len = s.length
      while pos < len
        # Skip whitespace
        pos += 1 while pos < len && s.getbyte(pos) <= 32
        break if pos >= len
        if s.getbyte(pos) == 40 # '(' -> type parameter like (255) or (20, 4)
          depth = 0
          i = pos
          while i < len
            ch = s.getbyte(i)
            depth += 1 if ch == 40
            if ch == 41
              depth -= 1
              if depth == 0
                pos = i + 1
                break
              end
            end
            i += 1
          end
          break
        end
        m = s[pos..].match(/\A([A-Za-z_][A-Za-z0-9_]*)/)
        break unless m
        word_up = m[1].upcase
        break if SQLITE_COL_CONSTRAINT_KEYWORDS.include?(word_up)
        pos += m[1].length
      end
      s[pos..].to_s.lstrip
    end

    def strip_top_level_default_clause(sql)
      out = +""
      i = 0
      len = sql.length
      depth = 0
      in_sq = false
      in_dq = false
      while i < len
        ch = sql[i]
        if in_sq
          out << ch
          if ch == "'"
            if sql[i + 1] == "'"
              out << "'"
              i += 1
            else
              in_sq = false
            end
          end
          i += 1
          next
        elsif in_dq
          out << ch
          if ch == '"'
            if sql[i + 1] == '"'
              out << '"'
              i += 1
            else
              in_dq = false
            end
          end
          i += 1
          next
        end
        if ch == "'"
          in_sq = true
          out << ch
          i += 1
          next
        elsif ch == '"'
          in_dq = true
          out << ch
          i += 1
          next
        elsif ch == "("
          depth += 1
          out << ch
          i += 1
          next
        elsif ch == ")"
          depth -= 1 if depth > 0
          out << ch
          i += 1
          next
        end
        if depth == 0 && (i == 0 || sql[i - 1].match?(/\s/)) && sql[i..].match?(/\ADEFAULT\b/i)
          j = i + 7
          j += 1 while j < len && sql[j].match?(/\s/)
          if j < len && sql[j] == "("
            d = 0
            sq = false
            dq = false
            while j < len
              c2 = sql[j]
              if sq
                if c2 == "'" && sql[j + 1] == "'"
                  j += 2
                  next
                end
                sq = false if c2 == "'"
              elsif dq
                if c2 == '"' && sql[j + 1] == '"'
                  j += 2
                  next
                end
                dq = false if c2 == '"'
              elsif c2 == "'"
                sq = true
              elsif c2 == '"'
                dq = true
              elsif c2 == "("
                d += 1
              elsif c2 == ")"
                d -= 1
                if d == 0
                  j += 1
                  break
                end
              end
              j += 1
            end
          elsif j < len && (sql[j] == "'" || sql[j] == '"')
            q = sql[j]
            j += 1
            while j < len
              if sql[j] == q
                if sql[j + 1] == q
                  j += 2
                  next
                end
                j += 1
                break
              end
              j += 1
            end
          else
            j += 1 while j < len && !sql[j].match?(/[\s,]/)
          end
          i = j
          next
        end
        out << ch
        i += 1
      end
      _collapse_unquoted_sql_ws(out)
    end

    def _collapse_unquoted_sql_ws(sql)
      res = +""
      i = 0
      len = sql.length
      in_sq = false
      in_dq = false
      prev_ws = false
      while i < len
        ch = sql[i]
        if in_sq
          res << ch
          if ch == "'"
            if sql[i + 1] == "'"
              res << "'"
              i += 1
            else
              in_sq = false
            end
          end
          prev_ws = false
        elsif in_dq
          res << ch
          if ch == '"'
            if sql[i + 1] == '"'
              res << '"'
              i += 1
            else
              in_dq = false
            end
          end
          prev_ws = false
        elsif ch == "'"
          in_sq = true
          res << ch
          prev_ws = false
        elsif ch == '"'
          in_dq = true
          res << ch
          prev_ws = false
        elsif ch =~ /\s/
          unless prev_ws || res.empty?
            res << " "
            prev_ws = true
          end
        else
          res << ch
          prev_ws = false
        end
        i += 1
      end
      res.chop! if prev_ws && res.end_with?(" ")
      res
    end

    def strip_top_level_not_null(sql)
      out = +""
      i = 0
      len = sql.length
      depth = 0
      in_sq = false
      in_dq = false
      while i < len
        ch = sql[i]
        if in_sq
          out << ch
          if ch == "'"
            if sql[i + 1] == "'"
              out << "'"
              i += 1
            else
              in_sq = false
            end
          end
          i += 1
          next
        elsif in_dq
          out << ch
          if ch == '"'
            if sql[i + 1] == '"'
              out << '"'
              i += 1
            else
              in_dq = false
            end
          end
          i += 1
          next
        end
        if ch == "'"
          in_sq = true
          out << ch
          i += 1
          next
        elsif ch == '"'
          in_dq = true
          out << ch
          i += 1
          next
        elsif ch == "("
          depth += 1
          out << ch
          i += 1
          next
        elsif ch == ")"
          depth -= 1 if depth > 0
          out << ch
          i += 1
          next
        end
        if depth == 0 && (i == 0 || sql[i - 1].match?(/\s/)) && (nm = sql[i..].match(/\ANOT\s+NULL\b/i))
          i += nm[0].length
          next
        end
        out << ch
        i += 1
      end
      _collapse_unquoted_sql_ws(out)
    end

    def change_column_null(table, column, null, default = NO_DEFAULT)
      table_str = table.to_s
      col_str = column.to_s
      col_down = col_str.downcase(:ascii)
      if !default.equal?(NO_DEFAULT) && null == false
        col_info = columns(table_str).find { |c| c.name.downcase(:ascii) == col_down }
        col_type = col_info ? col_info.type : :string
        execute_ddl_in_slot("UPDATE #{Connection.quote_identifier(table_str)} SET #{Connection.quote_identifier(col_str)} = #{quote_default_for_ddl(default, col_type)} WHERE #{Connection.quote_identifier(col_str)} IS NULL")
      end
      rebuild_sqlite_table_for_constraint(table_str, preserve_views: true) do |ddl|
        rewrite_ddl_items(ddl) do |items|
          items.map do |item|
            m = item.match(/\A(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))\s+(.+)\z/m)
            next item unless m
            ident = unescape_ddl_identifier(m[1], m[2], m[3], m[4]).to_s.downcase(:ascii)
            next item unless ident == col_down
            cleaned = "#{item[0, item.length - m[5].length]}#{strip_top_level_not_null(m[5])}"
            null == false ? "#{cleaned} NOT NULL" : cleaned
          end
        end
      end
    end

    def change_column_default(table, column, default_or_changes)
      table_str = table.to_s
      col_str = column.to_s
      col_down = col_str.downcase(:ascii)
      new_default = default_or_changes.is_a?(Hash) && default_or_changes.key?(:to) ? default_or_changes[:to] : default_or_changes
      col_info = columns(table_str).find { |c| c.name.downcase(:ascii) == col_down }
      col_type = col_info ? col_info.type : :string
      rebuild_sqlite_table_for_constraint(table_str, preserve_views: true) do |ddl|
        rewrite_ddl_items(ddl) do |items|
          items.map do |item|
            m = item.match(/\A(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))\s+(.+)\z/m)
            next item unless m
            ident = unescape_ddl_identifier(m[1], m[2], m[3], m[4]).to_s.downcase(:ascii)
            next item unless ident == col_down
            "#{item[0, item.length - m[5].length]}#{strip_top_level_default_clause(m[5])} DEFAULT #{new_default.nil? ? "NULL" : quote_default_for_ddl(new_default, col_type)}"
          end
        end
      end
    end

    def add_reference(table, ref_name, null: true, index: true, polymorphic: false, foreign_key: false, type: :integer, default: NO_DEFAULT, **_options)
      fk = :"#{ref_name}_id"
      alter_notified = false
      if foreign_key && !postgresql_adapter? && respond_to?(:alter_table, true)
        prev_ddl = @__rh_in_ddl_alter
        @__rh_in_ddl_alter = true
        begin
          alter_table(table.to_s) {}
          alter_notified = true
        ensure
          @__rh_in_ddl_alter = prev_ddl
        end
      end
      if polymorphic
        add_column(table, :"#{ref_name}_type", :string, null: null)
      end
      add_column(table, fk, type, null: null, default: default)
      if index
        idx_opts = index.is_a?(Hash) ? index.dup : {}
        cols = polymorphic ? [:"#{ref_name}_type", fk] : [fk]
        idx_opts[:name] ||= "index_#{table}_on_#{ref_name}" if polymorphic
        add_index(table, cols, **idx_opts)
      end
      if foreign_key
        fk_opts = foreign_key.is_a?(Hash) ? foreign_key : {}
        to_table = fk_opts[:to_table] || ActiveSupport::Inflector.pluralize(ref_name.to_s)
        prev_skip = @__rh_skip_alter_table_hook
        @__rh_skip_alter_table_hook = alter_notified
        begin
          add_foreign_key(table, to_table, column: fk, primary_key: fk_opts[:primary_key], on_delete: fk_opts[:on_delete], on_update: fk_opts[:on_update], name: fk_opts[:name])
        ensure
          @__rh_skip_alter_table_hook = prev_skip
        end
      end
      nil
    end
    alias_method :add_belongs_to, :add_reference

    def remove_reference(table, ref_name, polymorphic: false, index: true, foreign_key: false, **_options)
      fk = :"#{ref_name}_id"
      if foreign_key
        fk_opts = foreign_key.is_a?(Hash) ? foreign_key : {}
        to_table = fk_opts[:to_table] || ActiveSupport::Inflector.pluralize(ref_name.to_s)
        begin
          remove_foreign_key(table, to_table, column: fk)
        rescue StandardError
          nil
        end
      end
      if index
        idx_opts = index.is_a?(Hash) ? index : {}
        cols = polymorphic ? [:"#{ref_name}_type", fk] : [fk]
        remove_index(table, cols, name: idx_opts[:name], if_exists: true)
      end
      remove_column(table, fk)
      remove_column(table, :"#{ref_name}_type") if polymorphic
      nil
    end
    alias_method :remove_belongs_to, :remove_reference

    def remove_column(table, column, _type = nil, if_exists: false, **_options)
      return nil if if_exists && !column_exists?(table, column)
      col_name = column.to_s
      select_rows("PRAGMA index_list(#{quote(table.to_s)})").each do |idx|
        idx_name = idx[1].to_s
        origin = idx[3].to_s
        next if origin == "pk" || origin == "u"
        cols = select_rows("PRAGMA index_info(#{quote(idx_name)})").map { |info| info[2].to_s }
        if cols.include?(col_name)
          execute_ddl_in_slot("DROP INDEX IF EXISTS #{Connection.quote_identifier(idx_name)}")
        end
      end
      begin
        execute_ddl_in_slot("ALTER TABLE #{Connection.quote_identifier(table)} DROP COLUMN #{Connection.quote_identifier(column)}")
      rescue ActiveRecord::StatementInvalid
        # SQLite refuses ALTER TABLE DROP COLUMN when the column participates in
        # a FOREIGN KEY, CHECK constraint, UNIQUE constraint, or expression index.
        # Fall back to an atomic table rebuild (matching Rails' SQLite3Adapter).
        rebuild_sqlite_table_for_constraint(table.to_s, preserve_views: true, drop_columns: [col_name]) do |ddl|
          remove_column_from_ddl(ddl, col_name)
        end
      end
    end

    def rename_table(table, new_name)
      old_str = table.to_s
      new_str = new_name.to_s
      with_ddl_slot do
        run_atomic_ddl do
          old_indexes = select_rows("SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = #{quote(old_str)} AND sql IS NOT NULL")
          ActiveRecord.adapter.execute_ddl("ALTER TABLE #{Connection.quote_identifier(old_str)} RENAME TO #{Connection.quote_identifier(new_str)}")
          prefix = "index_#{old_str}_on_"
          new_prefix = "index_#{new_str}_on_"
          old_indexes.each do |idx_name, idx_sql|
            idx_name = idx_name.to_s
            next unless idx_name.start_with?(prefix)
            renamed = new_prefix + idx_name.delete_prefix(prefix)
            ActiveRecord.adapter.execute_ddl("DROP INDEX IF EXISTS #{Connection.quote_identifier(idx_name)}")
            rebuilt = idx_sql.to_s
              .sub(/\bINDEX\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)/i, "INDEX #{Connection.quote_identifier(renamed)}")
              .sub(/\bON\s+(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)/i, "ON #{Connection.quote_identifier(new_str)}")
            ActiveRecord.adapter.execute_ddl(rebuilt)
          end
        end
      end
      nil
    end

    def index_exists?(table, column = nil, name: nil, unique: false, **_options)
      want_cols = column.nil? ? nil : Array(column).map(&:to_s)
      want_name = name.nil? ? nil : name.to_s
      indexes(table).any? do |idx|
        next false if unique && !idx.unique
        next false if want_name && idx.name != want_name
        next false if want_cols && idx.columns != want_cols
        true
      end
    end

    def disable_referential_integrity(&block)
      Db.without_foreign_keys(&block)
    end

    def rename_column(table, old_name, new_name)
      table_str = table.to_s
      old_col = old_name.to_s
      new_col = new_name.to_s
      with_ddl_slot do
        run_atomic_ddl do
          old_indexes = select_rows("SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = #{quote(table_str)} AND sql IS NOT NULL")
          ActiveRecord.adapter.execute_ddl("ALTER TABLE #{Connection.quote_identifier(table_str)} RENAME COLUMN #{Connection.quote_identifier(old_col)} TO #{Connection.quote_identifier(new_col)}")
          old_indexes.each do |idx_name, _idx_sql|
            idx_name = idx_name.to_s
            cols = select_rows("PRAGMA index_info(#{quote(idx_name)})").sort_by { |i| i[0].to_i }.filter_map { |i| i[2]&.to_s }
            next unless cols.include?(new_col)
            old_cols = cols.map { |c| c == new_col ? old_col : c }
            expected_old = Connection.default_index_name(table_str, old_cols)
            next unless idx_name == expected_old
            new_idx_name = Connection.default_index_name(table_str, cols)
            next if new_idx_name == idx_name
            live_sql = select_value("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = #{quote(idx_name)}").to_s
            next if live_sql.empty?
            ActiveRecord.adapter.execute_ddl("DROP INDEX IF EXISTS #{Connection.quote_identifier(idx_name)}")
            rebuilt = live_sql.sub(/\bINDEX\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)/i, "INDEX #{Connection.quote_identifier(new_idx_name)}")
            ActiveRecord.adapter.execute_ddl(rebuilt)
          end
        end
      end
      nil
    end

    def add_index(table, columns, name: nil, unique: false, where: nil, order: {}, if_not_exists: false, **_options)
      cols_raw = columns.is_a?(Array) ? columns : [columns]
      cols = cols_raw.map(&:to_s)
      idx_name = (name || Connection.default_index_name(table, cols)).to_s
      sql = +"CREATE "
      sql << "UNIQUE " if unique
      sql << "INDEX "
      sql << "IF NOT EXISTS " if if_not_exists
      sql << "#{Connection.quote_identifier(idx_name)} ON #{Connection.quote_identifier(table)} ("
      sql << cols_raw.map { |c|
        direction = order.is_a?(Hash) ? order[c.to_sym] || order[c.to_s] : order
        written = if c.is_a?(Symbol)
          Connection.quote_identifier(c.to_s)
        elsif columns.is_a?(Array)
          s = c.to_s
          s.include?("(") || s.include?(")") ? s : Connection.quote_identifier(s)
        else
          s = c.to_s
          s.match?(/\A[a-zA-Z_][a-zA-Z0-9_]*\z/) ? Connection.quote_identifier(s) : s
        end
        direction.to_s.empty? ? written : "#{written} #{direction.to_s.upcase}"
      }.join(", ")
      sql << ")"
      sql << " WHERE #{where}" if where
      execute_ddl_in_slot(sql)
    end

    def add_columns(table, *columns, type:, **options)
      columns.each { |column| add_column(table, column, type, **options) }
      nil
    end

    def remove_columns(table, *columns, **options)
      columns.each { |column| remove_column(table, column, options[:type]) }
      nil
    end

    def add_timestamps(table, null: false, precision: 6, **options)
      add_column(table, :created_at, :datetime, null: null, precision: precision, **options)
      add_column(table, :updated_at, :datetime, null: null, precision: precision, **options)
    end

    def remove_timestamps(table, **_options)
      remove_columns(table, :updated_at, :created_at)
    end

    def rename_index(table, old_name, new_name)
      sql = select_value("SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = #{quote(table.to_s)} AND name = #{quote(old_name.to_s)}")
      raise ArgumentError, "Index '#{old_name}' on table '#{table}' does not exist" if sql.nil?
      renamed = sql.to_s.sub(/("(?:[^"]|"")*"|`[^`]*`|\[[^\]]*\]|\S+)(\s+ON\s)/i) { "#{Connection.quote_identifier(new_name)}#{$2}" }
      with_ddl_slot do
        run_atomic_ddl do
          ActiveRecord.adapter.execute_ddl("DROP INDEX #{Connection.quote_identifier(old_name)}")
          ActiveRecord.adapter.execute_ddl(renamed)
        end
      end
      nil
    end

    def create_join_table(table_1, table_2, column_options: {}, table_name: nil, **options)
      create_table(table_name || join_table_name_for(table_1, table_2), **options, id: false) do |t|
        [table_1, table_2].each { |table| t.references(ActiveSupport::Inflector.singularize(table.to_s), null: false, index: false, **column_options) }
        yield t if block_given?
      end
    end

    def drop_join_table(table_1, table_2, table_name: nil, **options)
      drop_table(table_name || join_table_name_for(table_1, table_2), **options.slice(:if_exists))
    end

    def join_table_name_for(table_1, table_2)
      [table_1.to_s, table_2.to_s].sort.join("\0").gsub(/^(.*[._])(.+)\0\1(.+)/, '\1\2_\3').tr("\0", "_")
    end
    private :join_table_name_for

    def remove_index(table, column = nil, name: nil, if_exists: false, **options)
      column ||= options[:column]
      idx_name = if name
        name.to_s
      elsif column
        cols = Array(column).map(&:to_s)
        Connection.default_index_name(table, cols)
      else
        raise ArgumentError, "remove_index requires column or name"
      end
      sql = +"DROP INDEX "
      sql << "IF EXISTS " if if_exists
      sql << Connection.quote_identifier(idx_name)
      execute_ddl_in_slot(sql)
    end

    def create_table(table, id: true, primary_key: nil, force: false, if_not_exists: false, **_options)
      if !is_a?(ActiveRecord::ConnectionAdapters::SecondaryConnection) && defined?(Db) && Db.respond_to?(:register_primary_table)
        Db.register_primary_table(table.to_s)
      end
      drop_table(table, if_exists: true) if force
      t = TableDefinition.new(self, table.to_s, id: id, primary_key: primary_key)
      yield t if block_given?
      sql = +"CREATE TABLE "
      sql << "IF NOT EXISTS " if if_not_exists
      body_parts = t.finalized_column_sqls + t.foreign_key_sqls + t.check_constraint_sqls
      sql << "#{Connection.quote_identifier(table)} (#{body_parts.join(", ")})"
      execute_ddl_in_slot(sql)
      t.indexes.each { |cols, opts| add_index(table, cols, **opts) }
      nil
    end

    def drop_table(table, if_exists: false, **_options)
      sql = +"DROP TABLE "
      sql << "IF EXISTS " if if_exists
      sql << Connection.quote_identifier(table)
      execute_ddl_in_slot(sql)
    end

    def change_table(table, **_options)
      t = Table.new(self, table.to_s)
      yield t if block_given?
      nil
    end

    private

    def schema_column_types_for_table(table_str)
      if defined?(ActiveRecord::Base) && ActiveRecord::Base.respond_to?(:descendants)
        ActiveRecord::Base.descendants.each do |klass|
          next if klass.respond_to?(:abstract_class?) && klass.abstract_class?
          next unless klass.respond_to?(:table_name) && klass.respond_to?(:schema_column_types)
          tname = begin
            klass.table_name.to_s
          rescue NotImplementedError
            next
          end
          next unless tname == table_str
          types = klass.schema_column_types
          return types if types.is_a?(Hash) && !types.empty?
        end
      end
      {}
    end

    def extract_check_constraints_from_ddl(table_str, ddl)
      out = []
      pos = 0
      while pos < ddl.length
        m = ddl.match(/(?:CONSTRAINT\s+(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|(\w+))\s+)?CHECK\s*\(/i, pos)
        break unless m
        cname = unescape_ddl_identifier(m[1], m[2], m[3], m[4])
        open_paren = m.end(0) - 1
        close_paren = matching_paren_index(ddl, open_paren)
        break if close_paren.nil?
        expr = ddl[(open_paren + 1)...close_paren].strip
        out << CheckConstraintDefinition.new(table_str, expr, cname ? { name: cname } : {})
        pos = close_paren + 1
      end
      out
    end

    def remove_check_constraint_from_ddl(ddl, expression: nil, name: nil)
      pos = 0
      while pos < ddl.length
        m = ddl.match(/(,\s*|\s+)(?:CONSTRAINT\s+(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|(\w+))\s+)?CHECK\s*\(/i, pos)
        break unless m
        cname = unescape_ddl_identifier(m[2], m[3], m[4], m[5])
        open_paren = m.end(0) - 1
        close_paren = matching_paren_index(ddl, open_paren)
        break if close_paren.nil?
        expr = ddl[(open_paren + 1)...close_paren].strip
        matched = if name
          cname.to_s == name.to_s
        elsif expression
          expr == expression.to_s.strip
        else
          false
        end
        if matched
          return "#{ddl[0...m.begin(0)]}#{ddl[(close_paren + 1)..]}"
        end
        pos = close_paren + 1
      end
      raise ArgumentError, "Table does not have a check constraint matching #{(name || expression).inspect}"
    end

    def unescape_ddl_identifier(dq, bt, br, bare)
      return dq.gsub('""', '"') if dq
      return bt.gsub("``", "`") if bt
      return br if br
      bare
    end

    def matching_paren_index(text, open_idx)
      depth = 0
      i = open_idx
      in_quote = nil
      while i < text.length
        ch = text[i]
        if in_quote
          if ch == in_quote
            if text[i + 1] == in_quote
              i += 1
            else
              in_quote = nil
            end
          end
        elsif ch == "'" || ch == '"'
          in_quote = ch
        elsif ch == "("
          depth += 1
        elsif ch == ")"
          depth -= 1
          return i if depth == 0
        end
        i += 1
      end
      nil
    end

    def tables_referencing_table(table_str)
      target = table_str.downcase(:ascii)
      refs = []
      select_rows("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").each do |row|
        other = row[0].to_s
        fks = select_rows("PRAGMA foreign_key_list(#{quote(other)})")
        refs << other if fks.any? { |fk| fk[2].to_s.downcase(:ascii) == target }
      end
      refs
    end

    def with_ddl_slot
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        yield
      ensure
        Db.leave_slot if @slot != -1
      end
    end

    def _sqlite_transaction_open?
      is_a?(ActiveRecord::ConnectionAdapters::SecondaryConnection) ? @__rh_pool.transaction_open? : Db.transaction_open?
    end

    def run_atomic_ddl
      if _sqlite_transaction_open?
        sp = "rh_ddl_#{SecureRandom.hex(4)}"
        ActiveRecord.adapter.execute_ddl("SAVEPOINT #{sp}")
        begin
          yield
          ActiveRecord.adapter.execute_ddl("RELEASE SAVEPOINT #{sp}")
        rescue Exception
          begin
            ActiveRecord.adapter.execute_ddl("ROLLBACK TO SAVEPOINT #{sp}")
            ActiveRecord.adapter.execute_ddl("RELEASE SAVEPOINT #{sp}")
          rescue Exception
            nil
          end
          raise
        end
      else
        ActiveRecord.adapter.execute_ddl("BEGIN IMMEDIATE")
        begin
          yield
          ActiveRecord.adapter.execute_ddl("COMMIT")
        rescue Exception
          begin
            ActiveRecord.adapter.execute_ddl("ROLLBACK")
          rescue Exception
            nil
          end
          raise
        end
      end
    end

    def extract_index_expression_from_ddl(ddl)
      m = ddl.match(/\bON\s+(?:(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(.]+)\.)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)(?:\s+USING\s+\w+)?\s*\(/i)
      return nil unless m
      open_idx = m.end(0) - 1
      close_idx = matching_paren_index(ddl, open_idx)
      return nil unless close_idx
      ddl[(open_idx + 1)...close_idx].strip
    end

    def rewrite_ddl_items(ddl)
      hdr = ddl.match(/\ACREATE\s+(?:TEMP(?:ORARY)?\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(.]+)\.)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)\s*\(/i)
      open_idx = hdr ? (hdr.end(0) - 1) : ddl.index("(")
      close_idx = open_idx && matching_paren_index(ddl, open_idx)
      raise ArgumentError, "Cannot parse CREATE TABLE SQL" if close_idx.nil?
      inner = ddl[(open_idx + 1)...close_idx]
      items = []
      start = 0
      depth = 0
      in_quote = nil
      i = 0
      while i < inner.length
        ch = inner[i]
        if in_quote
          if in_quote == "]"
            in_quote = nil if ch == "]"
          elsif ch == in_quote
            if inner[i + 1] == in_quote
              i += 1
            else
              in_quote = nil
            end
          end
        elsif ch == "'" || ch == '"' || ch == "`"
          in_quote = ch
        elsif ch == "["
          in_quote = "]"
        elsif ch == "("
          depth += 1
        elsif ch == ")"
          depth -= 1
        elsif ch == "," && depth == 0
          items << inner[start...i].strip
          start = i + 1
        end
        i += 1
      end
      tail = inner[start..].to_s.strip
      items << tail unless tail.empty?
      kept = yield items
      "#{ddl[0..open_idx]}#{kept.join(", ")}#{ddl[close_idx..]}"
    end

    def remove_column_from_ddl(ddl, col_name)
      hdr = ddl.match(/\ACREATE\s+(?:TEMP(?:ORARY)?\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(.]+)\.)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)\s*\(/i)
      open_idx = hdr ? (hdr.end(0) - 1) : ddl.index("(")
      close_idx = open_idx && matching_paren_index(ddl, open_idx)
      raise ArgumentError, "Cannot parse CREATE TABLE SQL for drop column #{col_name}" if close_idx.nil?
      inner = ddl[(open_idx + 1)...close_idx]
      items = []
      start = 0
      depth = 0
      in_quote = nil
      i = 0
      while i < inner.length
        ch = inner[i]
        if in_quote
          if in_quote == "]"
            in_quote = nil if ch == "]"
          elsif ch == in_quote
            if inner[i + 1] == in_quote
              i += 1
            else
              in_quote = nil
            end
          end
        elsif ch == "'" || ch == '"' || ch == "`"
          in_quote = ch
        elsif ch == "["
          in_quote = "]"
        elsif ch == "("
          depth += 1
        elsif ch == ")"
          depth -= 1
        elsif ch == "," && depth == 0
          items << inner[start...i].strip
          start = i + 1
        end
        i += 1
      end
      tail = inner[start..].to_s.strip
      items << tail unless tail.empty?
      target_down = col_name.to_s.downcase(:ascii)
      kept = items.reject do |item|
        if (m = item.match(/\A(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))\s+/))
          ident = unescape_ddl_identifier(m[1], m[2], m[3], m[4]).to_s.downcase(:ascii)
          next true if ident == target_down
        end
        if (fk = item.match(/\A(?:CONSTRAINT\s+\S+\s+)?FOREIGN\s+KEY\s*\(\s*(?:"((?:[^"]|"")+)"|`((?:[^`]|``)+)`|\[([^\]]+)\]|([A-Za-z_][A-Za-z0-9_]*))\s*\)/i))
          fk_col = unescape_ddl_identifier(fk[1], fk[2], fk[3], fk[4]).to_s.downcase(:ascii)
          next true if fk_col == target_down
        end
        false
      end
      "#{ddl[0..open_idx]}#{kept.join(", ")}#{ddl[close_idx..]}"
    end

    def rebuild_sqlite_table_for_constraint(table_str, preserve_views: false, drop_columns: [])
      with_ddl_slot do
        resolved = select_rows("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
          .find { |r| r[0].to_s.downcase(:ascii) == table_str.to_s.downcase(:ascii) }
        raise ArgumentError, "Table #{table_str} does not exist" if resolved.nil? || resolved[1].to_s.empty?
        table_str = resolved[0].to_s
        ddl = resolved[1].to_s
        tmp_table = nil
        loop do
          candidate = "__rh_rebuild_#{table_str}_#{SecureRandom.hex(4)}"
          unless table_exists?(candidate)
            tmp_table = candidate
            break
          end
        end

        new_ddl = yield ddl, tmp_table, table_str
        drop_set = drop_columns.map { |c| c.to_s.downcase(:ascii) }
        index_sqls = select_rows("SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = #{quote(table_str)} AND sql IS NOT NULL").filter_map do |r|
          idx_name = r[0].to_s
          idx_sql = r[1].to_s
          if !drop_set.empty?
            info_rows = select_rows("PRAGMA index_info(#{quote(idx_name)})")
            icols = info_rows.filter_map { |info| info[2]&.to_s&.downcase(:ascii) }
            next nil if icols.any? { |c| drop_set.include?(c) }
            has_expr_col = info_rows.any? { |info| info[2].nil? }
            if has_expr_col || idx_sql.match?(/\bWHERE\b/i)
              next nil if index_sql_references_any_column?(idx_sql, drop_set)
            end
          end
          idx_sql
        end
        trigger_sqls = select_rows("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = #{quote(table_str)} AND sql IS NOT NULL").map { |r| r[0].to_s }
        view_defs = if preserve_views
          select_rows("SELECT name, sql FROM sqlite_master WHERE type = 'view' AND sql IS NOT NULL ORDER BY rowid").map { |r| [r[0].to_s, r[1].to_s] }
        else
          []
        end
        prev_seq = if table_exists?("sqlite_sequence")
          select_value("SELECT seq FROM sqlite_sequence WHERE name = #{quote(table_str)}")
        end
        cols = column_names(table_str).reject { |c| drop_set.include?(c.downcase(:ascii)) }
        col_list = cols.map { |c| Connection.quote_identifier(c) }.join(", ")

        tmp_ddl = new_ddl.sub(
          /\ACREATE\s+(?:TEMP(?:ORARY)?\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(.]+)\.)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)/i,
          "CREATE TABLE #{Connection.quote_identifier(tmp_table)}"
        )
        raise ArgumentError, "Cannot rewrite CREATE TABLE SQL for #{table_str}" if tmp_ddl == new_ddl

        if !@__rh_skip_alter_table_hook && respond_to?(:alter_table, true)
          prev_ddl = @__rh_in_ddl_alter
          @__rh_in_ddl_alter = true
          begin
            alter_table(table_str) {}
          ensure
            @__rh_in_ddl_alter = prev_ddl
          end
        end

        in_txn = _sqlite_transaction_open?
        fk_was = select_value("PRAGMA foreign_keys").to_i
        disabled_fk = false
        if fk_was == 1 && !in_txn
          ActiveRecord.adapter.execute_ddl("PRAGMA foreign_keys = OFF")
          disabled_fk = (select_value("PRAGMA foreign_keys").to_i == 0)
        end

        if select_value("PRAGMA foreign_keys").to_i == 1
          referencing = tables_referencing_table(table_str)
          unless referencing.empty?
            raise ActiveRecord::StatementInvalid,
              "Cannot rebuild table #{table_str} while foreign_keys are enforced inside an active transaction " \
              "(referenced by: #{referencing.join(", ")}); use disable_ddl_transaction! or run outside a transaction"
          end
        end

        deferred_fk = in_txn && fk_was == 1 && select_value("PRAGMA defer_foreign_keys").to_i == 0
        begin
          # Not `foreign_keys = OFF`: SQLite ignores that inside a transaction.
          ActiveRecord.adapter.execute_ddl("PRAGMA defer_foreign_keys = ON") if deferred_fk
          # Not a `foreign_key_check` at the end: Rails runs none, and a row that points nowhere since long ago would stop every rebuild.
          run_atomic_ddl do
            ActiveRecord.adapter.execute_ddl(tmp_ddl)
            ActiveRecord.adapter.execute_ddl("INSERT INTO #{Connection.quote_identifier(tmp_table)} (#{col_list}) SELECT #{col_list} FROM #{Connection.quote_identifier(table_str)}") unless cols.empty?
            view_defs.reverse_each { |vname, _| ActiveRecord.adapter.execute_ddl("DROP VIEW IF EXISTS #{Connection.quote_identifier(vname)}") }
            ActiveRecord.adapter.execute_ddl("DROP TABLE #{Connection.quote_identifier(table_str)}")
            ActiveRecord.adapter.execute_ddl("ALTER TABLE #{Connection.quote_identifier(tmp_table)} RENAME TO #{Connection.quote_identifier(table_str)}")
            index_sqls.each { |idx_sql| ActiveRecord.adapter.execute_ddl(idx_sql) }
            trigger_sqls.each { |trig_sql| ActiveRecord.adapter.execute_ddl(trig_sql) }
            view_defs.each { |_, vsql| ActiveRecord.adapter.execute_ddl(vsql) }
            if !prev_seq.nil? && table_exists?("sqlite_sequence")
              cur_seq = select_value("SELECT seq FROM sqlite_sequence WHERE name = #{quote(table_str)}")
              if cur_seq.nil?
                ActiveRecord.adapter.execute_ddl("INSERT INTO sqlite_sequence (name, seq) VALUES (#{quote(table_str)}, #{prev_seq.to_i})")
              elsif cur_seq.to_i < prev_seq.to_i
                ActiveRecord.adapter.execute_ddl("UPDATE sqlite_sequence SET seq = #{prev_seq.to_i} WHERE name = #{quote(table_str)}")
              end
            end
          end
        ensure
          ActiveRecord.adapter.execute_ddl("PRAGMA foreign_keys = ON") if disabled_fk
          ActiveRecord.adapter.execute_ddl("PRAGMA defer_foreign_keys = OFF") if deferred_fk
        end
        nil
      end
    end

    def index_sql_references_any_column?(idx_sql, drop_set)
      open_paren = idx_sql.index("(")
      return false if open_paren.nil?
      expr_part = idx_sql[open_paren..]
      # Strip single-quoted SQL string literals so string constants never match column names.
      scrubbed = expr_part.gsub(/'(?:''|[^'])*'/, "''")
      scrubbed.scan(/"((?:[^"]|"")*)"|`((?:[^`]|``)*)`|\[([^\]]*)\]|([A-Za-z_][A-Za-z0-9_]*)(\s*\()?/) do |dq, bt, br, bare, paren|
        ident = if dq
          dq.gsub('""', '"')
        elsif bt
          bt.gsub('``', '`')
        elsif br
          br
        elsif bare && paren.nil?
          bare
        end
        return true if ident && drop_set.include?(ident.downcase(:ascii))
      end
      false
    end

    def execute_ddl_in_slot(sql)
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        ActiveRecord.adapter.execute_ddl(sql)
        nil
      ensure
        Db.leave_slot if @slot != -1
      end
    end

    def quote_default_for_ddl(default, type)
      return "NULL" if default.nil?
      if type.to_sym == :boolean
        return default ? "1" : "0"
      end
      if (type.to_sym == :json || type.to_sym == :jsonb) && !default.is_a?(String)
        return quote(RoundhouseJsonColumn.dump(default))
      end
      return quote(RoundhouseJsonColumn.dump_hstore(default)) if type.to_sym == :hstore
      quote(default)
    end

    class TableDefinition
      attr_reader :column_sqls, :indexes, :check_constraint_sqls, :foreign_key_sqls

      def initialize(connection, table_name, id: true, primary_key: nil)
        @connection = connection
        @table_name = table_name
        @column_sqls = []
        @column_names = []
        @indexes = []
        @check_constraint_sqls = []
        @foreign_key_sqls = []
        @primary_key = primary_key
        @auto_primary_key = nil
        if !primary_key.is_a?(Array) && id != false
          pk_name = (primary_key || "id").to_s
          @auto_primary_key = pk_name
          pk_def = if id == true || id.to_sym == :primary_key || id.to_sym == :integer || id.to_sym == :bigint
            "#{Connection.quote_identifier(pk_name)} integer PRIMARY KEY AUTOINCREMENT NOT NULL"
          else
            sql_type = id.to_sym == :uuid ? "varchar" : Connection.sqlite_type_sql(id.to_sym)
            "#{Connection.quote_identifier(pk_name)} #{sql_type} PRIMARY KEY NOT NULL"
          end
          @column_sqls << pk_def
          @column_names << pk_name
        end
      end

      def finalized_column_sqls
        cols = @column_sqls.dup
        return cols if @primary_key.nil? || !@auto_primary_key.nil?
        if @primary_key.is_a?(Array)
          pk_cols = @primary_key.map { |c| Connection.quote_identifier(c) }
          cols << "PRIMARY KEY (#{pk_cols.join(", ")})" unless pk_cols.empty?
        else
          pk_str = @primary_key.to_s
          idx = @column_names.index { |n| n.casecmp?(pk_str) }
          if idx
            cols[idx] = "#{cols[idx]} PRIMARY KEY" unless cols[idx].match?(/\bPRIMARY\s+KEY\b/i)
          else
            cols.unshift("#{Connection.quote_identifier(pk_str)} integer PRIMARY KEY AUTOINCREMENT NOT NULL")
          end
        end
        cols
      end

      %i[string text integer bigint float decimal boolean datetime timestamp date time json jsonb hstore binary].each do |kind|
        define_method(kind) do |name, default: Connection::NO_DEFAULT, null: true, limit: nil, precision: nil, scale: nil, index: false, **_opts|
          if @auto_primary_key && @auto_primary_key.casecmp?(name.to_s)
            raise ArgumentError, "you can't redefine the primary key column '#{name}'. To define a custom primary key, pass { id: false } to create_table."
          end
          col = +"#{Connection.quote_identifier(name)} #{Connection.sqlite_type_sql(kind, limit: limit, precision: precision, scale: scale)}"
          unless default.equal?(Connection::NO_DEFAULT)
            col << " DEFAULT " << @connection.send(:quote_default_for_ddl, default, kind)
          end
          col << " NOT NULL" if null == false
          @column_sqls << col
          @column_names << name.to_s
          if index
            @indexes << [[name], index.is_a?(Hash) ? index : {}]
          end
        end
      end

      def timestamps(null: false, **_opts)
        datetime(:created_at, null: null)
        datetime(:updated_at, null: null)
      end

      def references(name, null: true, index: true, polymorphic: false, foreign_key: false, type: :integer, default: Connection::NO_DEFAULT, **_opts)
        fk = :"#{name}_id"
        if polymorphic
          string(:"#{name}_type", null: null)
          public_send(type, fk, null: null, default: default)
          if index
            idx_opts = index.is_a?(Hash) ? index.dup : {}
            idx_opts[:name] ||= "index_#{@table_name}_on_#{name}"
            @indexes << [[:"#{name}_type", fk], idx_opts]
          end
        else
          public_send(type, fk, null: null, default: default)
          @indexes << [[fk], index.is_a?(Hash) ? index : {}] if index
        end
        if foreign_key
          fk_opts = foreign_key.is_a?(Hash) ? foreign_key : {}
          to_table = fk_opts[:to_table] || ActiveSupport::Inflector.pluralize(name.to_s)
          foreign_key(to_table, column: fk, primary_key: fk_opts[:primary_key], on_delete: fk_opts[:on_delete], on_update: fk_opts[:on_update], name: fk_opts[:name])
        end
      end
      alias_method :belongs_to, :references

      def foreign_key(to_table, column: nil, primary_key: nil, on_delete: nil, on_update: nil, name: nil, **_opts)
        to_str = to_table.to_s
        col = (column || "#{ActiveSupport::Inflector.singularize(to_str)}_id").to_s
        @foreign_key_sqls << Connection.foreign_key_sql(to_str, column: col, primary_key: primary_key, on_delete: on_delete, on_update: on_update, name: name)
      end

      def index(columns, **opts)
        @indexes << [columns, opts]
      end

      def check_constraint(expression, name: nil, **_opts)
        @check_constraint_sqls << (name ? "CONSTRAINT #{Connection.quote_identifier(name)} CHECK (#{expression})" : "CHECK (#{expression})")
      end
    end

    class Table
      def initialize(connection, table_name)
        @connection = connection
        @table_name = table_name
      end

      %i[string text integer bigint float decimal boolean datetime timestamp date time json jsonb hstore binary].each do |kind|
        define_method(kind) do |*names, index: false, **opts|
          names.each do |name|
            @connection.add_column(@table_name, name, kind, **opts)
            if index
              idx_opts = index.is_a?(Hash) ? index : {}
              @connection.add_index(@table_name, name, **idx_opts)
            end
          end
        end
      end

      def timestamps(null: false, **opts)
        datetime(:created_at, :updated_at, null: null, **opts)
      end

      def references(name, **opts)
        @connection.add_reference(@table_name, name, **opts)
      end
      alias_method :belongs_to, :references

      def index(columns, **opts)
        @connection.add_index(@table_name, columns, **opts)
      end

      def remove_index(column = nil, **opts)
        @connection.remove_index(@table_name, column, **opts)
      end

      def remove(*columns, **opts)
        columns.each { |c| @connection.remove_column(@table_name, c, **opts) }
      end

      def rename(old_name, new_name)
        @connection.rename_column(@table_name, old_name, new_name)
      end

      def change(column, type, **opts)
        @connection.change_column(@table_name, column, type, **opts)
      end

      def check_constraint(expression, **opts)
        @connection.add_check_constraint(@table_name, expression, **opts)
      end

      def foreign_key(to_table, **opts)
        @connection.add_foreign_key(@table_name, to_table, **opts)
      end
    end
  end

  class Migration
    class << self
      attr_accessor :verbose

      def [](_version)
        self
      end

      def suppress_messages
        save = verbose
        self.verbose = false
        yield
      ensure
        self.verbose = save
      end

      def disable_ddl_transaction!
        @disable_ddl_transaction = true
      end

      def disable_ddl_transaction
        !!@disable_ddl_transaction
      end
    end
    self.verbose = true

    attr_accessor :name, :version

    def initialize(name = self.class.name, version = nil)
      @name = name
      @version = version
      @reverting = false
    end

    def disable_ddl_transaction
      self.class.disable_ddl_transaction
    end

    attr_writer :connection

    def connection
      if @connection
        @connection
      elsif defined?(Db) && Db.respond_to?(:active_db_pool) && (active = Db.active_db_pool) && active.respond_to?(:connection)
        active.connection
      else
        ActiveRecord::Base.connection
      end
    end

    def reverting?
      @__command_recorder ? @__command_recorder.reverting? : false
    end

    def revert(*migration_classes, &block)
      migration_classes.reverse_each do |klass|
        inst = klass.new
        inst.connection = connection if @connection && inst.respond_to?(:connection=)
        inst.migrate(:down)
      end
      record_or_replay { |recorder| recorder.revert(&block) } if block_given?
      nil
    end

    def reversible
      direction = ReversibleDirection.new(reverting? ? :down : :up)
      execute_block { yield direction }
    end

    def up_only(&block)
      execute_block(&block) unless reverting?
    end

    # Not at once while a recorder stands: the block runs in its turn among the commands reversed around it.
    def execute_block(&block)
      if @__command_recorder
        @__command_recorder.record(:execute_block, [], {}, block)
        nil
      else
        yield
      end
    end
    private :execute_block

    def record_or_replay
      return yield(@__command_recorder) if @__command_recorder
      recorder = CommandRecorder.new(self)
      @__command_recorder = recorder
      begin
        yield recorder
      ensure
        @__command_recorder = nil
      end
      recorder.commands.each do |cmd, args, kwargs, blk|
        if cmd == :execute_block
          blk.call
        elsif kwargs.empty?
          connection.public_send(cmd, *args, &blk)
        else
          connection.public_send(cmd, *args, **kwargs, &blk)
        end
      end
    end
    private :record_or_replay

    class ReversibleDirection
      def initialize(direction)
        @direction = direction
      end

      def up
        yield if @direction == :up
      end

      def down
        yield if @direction == :down
      end
    end

    class CommandRecorder
      attr_reader :commands, :delegate

      def initialize(delegate = nil, reverting: false)
        @delegate = delegate
        @migration = delegate
        @reverting = reverting
        @commands = []
      end

      def reverting?
        !!@reverting
      end

      def record(method, args, kwargs, block)
        @commands << (@reverting ? inverse_of(method, args, kwargs, block) : [method, args, kwargs, block])
      end

      def revert
        @reverting = !@reverting
        before = @commands
        @commands = []
        yield if block_given?
        nil
      ensure
        @commands = before.concat(@commands.reverse)
        @reverting = !@reverting
      end

      # Each change on its own, or none of them could be reversed.
      def change_table(table, **_options)
        yield ActiveRecord::Connection::Table.new(self, table)
        nil
      end

      def say(*_args)
        nil
      end

      def say_with_time(*_args)
        yield if block_given?
      end

      def suppress_messages
        yield if block_given?
      end

      def method_missing(name, *args, **kwargs, &block)
        sym = name.to_sym
        if ActiveRecord::Migration::RECORDABLE_COMMANDS.include?(sym) ||
           (@reverting && ActiveRecord::Migration::REVERT_ONLY_WRITE_COMMANDS.include?(sym))
          record(sym, args, kwargs, block)
          return nil
        end
        if @delegate && @delegate.respond_to?(name)
          return kwargs.empty? ? @delegate.public_send(name, *args, &block) : @delegate.public_send(name, *args, **kwargs, &block)
        end
        super
      end

      def respond_to_missing?(name, include_private = false)
        sym = name.to_sym
        ActiveRecord::Migration::RECORDABLE_COMMANDS.include?(sym) ||
          (@reverting && ActiveRecord::Migration::REVERT_ONLY_WRITE_COMMANDS.include?(sym)) ||
          (@delegate && @delegate.respond_to?(name, include_private)) ||
          super
      end

      def inverse_of(method, args, kwargs, block)
        irreversible = ->(why) { raise IrreversibleMigration, why }
        swapped = ->(from, to) { kwargs.key?(from) ? kwargs.except(from).merge(to => kwargs[from]) : kwargs }
        case method
        when :execute_block
          [method, args, kwargs, block]
        when :create_table
          [:drop_table, args, kwargs.except(:if_not_exists), block]
        when :drop_table
          irreversible.("To avoid mistakes, drop_table is only reversible if given a single table name.") if args.length > 1
          irreversible.("To avoid mistakes, drop_table is only reversible if given options or a block (can be empty).") if block.nil? && kwargs.except(:if_exists).empty?
          [:create_table, args, kwargs.except(:if_exists), block]
        when :create_join_table
          [:drop_join_table, args, kwargs, block]
        when :drop_join_table
          [:create_join_table, args, kwargs, block]
        when :rename_table
          [:rename_table, [args[1], args[0]], kwargs, nil]
        when :add_column
          [:remove_column, args, swapped.(:if_not_exists, :if_exists), nil]
        when :remove_column
          irreversible.("remove_column is only reversible if given a type.") if args.length < 3
          [:add_column, args, swapped.(:if_exists, :if_not_exists), nil]
        when :add_columns
          [:remove_columns, args, kwargs, nil]
        when :remove_columns
          irreversible.("remove_columns is only reversible if given a type.") unless kwargs.key?(:type)
          [:add_columns, args, kwargs, nil]
        when :rename_column
          [:rename_column, [args[0], args[2], args[1]], {}, nil]
        when :rename_index
          [:rename_index, [args[0], args[2], args[1]], {}, nil]
        when :add_timestamps
          [:remove_timestamps, args, kwargs, nil]
        when :remove_timestamps
          [:add_timestamps, args, kwargs, nil]
        when :add_index
          [:remove_index, args, swapped.(:if_not_exists, :if_exists), nil]
        when :remove_index
          columns = args[1] || kwargs[:column]
          irreversible.("remove_index is only reversible if given a :column option.") if columns.nil?
          [:add_index, [args[0], columns], swapped.(:if_exists, :if_not_exists).except(:column), nil]
        when :add_reference, :add_belongs_to
          [:remove_reference, args, kwargs, nil]
        when :remove_reference, :remove_belongs_to
          [:add_reference, args, kwargs, nil]
        when :add_foreign_key
          [:remove_foreign_key, args, kwargs.except(:validate), nil]
        when :remove_foreign_key
          to_table = args[1] || kwargs[:to_table]
          irreversible.("remove_foreign_key is only reversible if given a second table") if to_table.nil?
          [:add_foreign_key, [args[0], to_table], kwargs.except(:to_table), nil]
        when :add_check_constraint
          [:remove_check_constraint, args, kwargs.except(:validate), nil]
        when :remove_check_constraint
          irreversible.("remove_check_constraint is only reversible if given an expression.") if args.length < 2
          [:add_check_constraint, args, kwargs, nil]
        when :change_column_default
          changes = args[2].is_a?(Hash) ? args[2] : kwargs
          irreversible.("change_column_default is only reversible if given a :from and :to option.") unless changes.key?(:from) && changes.key?(:to)
          [:change_column_default, args[0, 2], { from: changes[:to], to: changes[:from] }, nil]
        when :enable_extension
          [:disable_extension, args, kwargs, nil]
        when :disable_extension
          [:enable_extension, args, kwargs, nil]
        when :change_column_null
          [:change_column_null, [args[0], args[1], !args[2], *args.drop(3)], kwargs, nil]
        else
          irreversible.("Cannot reverse migration command: #{method}")
        end
      end
    end

    def migrate(direction)
      dir = direction.to_sym
      case dir
      when :up
        respond_to?(:up) ? up : change
      when :down
        if respond_to?(:down)
          down
        elsif respond_to?(:change)
          revert { change }
        else
          raise IrreversibleMigration, "down is not defined for #{self.class}"
        end
      else
        raise ArgumentError, "Unknown migration direction: #{direction.inspect}"
      end
    end

    def say(message, subitem = false)
      return unless ActiveRecord::Migration.verbose
      puts "#{subitem ? "   ->" : "--"} #{message}"
    end

    def say_with_time(message)
      say(message)
      started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      result = yield
      elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - started
      say(format("%.4fs", elapsed), true)
      say("#{result} rows", true) if result.is_a?(Integer)
      result
    end

    RECORDABLE_COMMANDS = %i[
      add_column remove_column rename_column change_column change_column_default change_column_null
      add_columns remove_columns
      add_index remove_index rename_index
      create_table drop_table rename_table change_table create_join_table drop_join_table
      add_reference remove_reference add_belongs_to remove_belongs_to
      add_foreign_key remove_foreign_key
      add_check_constraint remove_check_constraint
      add_timestamps remove_timestamps
      enable_extension disable_extension
      execute
    ].freeze

    REVERT_ONLY_WRITE_COMMANDS = %i[
      insert update delete exec_query exec_insert exec_update exec_delete
    ].freeze

    def method_missing(name, *args, **kwargs, &block)
      sym = name.to_sym
      return @__command_recorder.change_table(*args, **kwargs, &block) if @__command_recorder && sym == :change_table && block
      if @__command_recorder && (RECORDABLE_COMMANDS.include?(sym) || (@__command_recorder.reverting? && REVERT_ONLY_WRITE_COMMANDS.include?(sym)))
        @__command_recorder.record(sym, args, kwargs, block)
        return nil
      end
      if connection.respond_to?(name)
        connection.public_send(name, *args, **kwargs, &block)
      else
        super
      end
    end

    def respond_to_missing?(name, include_private = false)
      connection.respond_to?(name) || super
    end
  end

  module DynamicTableModel
    module ClassMethods
      def table_name
        @__dynamic_table_name
      end

      def _table_sql
        Connection.quote_identifier(table_name)
      end

      def reset_column_information
        @__rh_column_defaults = nil
        @__dyn_columns_meta = nil
        __dyn_columns_meta unless ActiveRecord.adapter.nil?
        nil
      end

      def __dyn_columns_meta
        return @__dyn_columns_meta if @__dyn_columns_meta
        conn = ActiveRecord::Base.connection
        pg = conn.respond_to?(:postgresql_adapter?) && conn.postgresql_adapter?
        rows = conn.table_info_rows(table_name)
        known_types = conn.respond_to?(:schema_column_types_for_table, true) ? conn.send(:schema_column_types_for_table, table_name.to_s) : {}
        meta = rows.map do |row|
          col_name = row[1].to_s
          sql_type = row[2].to_s
          nullable = row[3].to_i == 0
          col_type = known_types[col_name.to_sym] || ActiveRecord::Column.new(col_name, sql_type, nullable).type
          {
            name: col_name,
            sym: col_name.to_sym,
            sql_type: sql_type,
            null: nullable,
            type: col_type,
            default_raw: row[4],
            pk: row[5].to_i > 0,
            pg: pg,
          }
        end
        @__dyn_columns_meta = meta
        __install_dyn_column_accessors!(meta)
        meta
      end

      def __dyn_column_by_name(name)
        key = name.to_s
        __dyn_columns_meta.find { |c| c[:name] == key }
      end

      def __install_dyn_column_accessors!(meta)
        unless @__dyn_attr_module
          @__dyn_attr_module = Module.new
          include(@__dyn_attr_module)
        end
        mod = @__dyn_attr_module
        wanted = {}
        meta.each do |col|
          cname = col[:name]
          wanted[cname.to_sym] = true
          wanted[:"#{cname}="] = true
          wanted[:"#{cname}?"] = true
        end
        mod.instance_methods(false).each do |existing|
          mod.remove_method(existing) unless wanted[existing]
        end
        meta.each do |col|
          cname = col[:name]
          unless mod.method_defined?(cname.to_sym, false)
            mod.define_method(cname.to_sym) { @__dyn_attrs[cname] }
            mod.define_method(:"#{cname}=") { |v| self[cname] = v }
            mod.define_method(:"#{cname}?") { ActiveSupport.present?(@__dyn_attrs[cname]) }
          end
        end
      end

      def schema_columns
        __dyn_columns_meta.map { |c| c[:sym] }
      end

      def column_names
        __dyn_columns_meta.map { |c| c[:name] }
      end

      def columns
        __dyn_columns_meta.map { |c| ActiveRecord::Column.new(c[:name], c[:sql_type], c.key?(:null) ? c[:null] : true) }
      end

      def _columns_sql
        __dyn_columns_meta.map { |c| Connection.quote_identifier(c[:name]) }.join(", ")
      end

      def primary_key
        found = __dyn_columns_meta.find { |c| c[:pk] }
        found ? found[:name] : "id"
      end

      def schema_boolean_columns
        __dyn_columns_meta.select { |c| c[:type] == :boolean }.map { |c| c[:sym] }
      end

      def schema_time_columns
        __dyn_columns_meta.select { |c| c[:type] == :datetime || c[:type] == :time }.map { |c| c[:sym] }
      end

      def schema_date_columns
        __dyn_columns_meta.select { |c| c[:type] == :date }.map { |c| c[:sym] }
      end

      def decode_plucked(column, value)
        meta = __dyn_column_by_name(column)
        meta ? __decode_dyn_value(meta, value) : value
      end

      def encode_written(column, value)
        meta = __dyn_column_by_name(column)
        return RoundhouseJsonColumn.cast_hstore(value) if meta && meta[:type] == :hstore
        meta ? __encode_dyn_value(meta, value) : value
      end

      def __decode_dyn_value(meta, value)
        return nil if value.nil?
        case meta[:type]
        when :boolean
          return true if value == true || value == 1 || value == "1" || value == "t" || value == "true"
          return false if value == false || value == 0 || value == "0" || value == "f" || value == "false"
          !!value
        when :json, :jsonb
          value.is_a?(String) ? RoundhouseJsonColumn.load(value) : value
        when :hstore
          value.is_a?(String) ? RoundhouseJsonColumn.load_hstore(value) : value
        else
          value
        end
      end

      # The columns whose value a record holds as an object changed in place.
      def __held_dyn_column_names
        __dyn_columns_meta.select { |c| %i[json jsonb hstore].include?(c[:type]) && !c[:sql_type].end_with?("[]") }.map { |c| c[:name] }
      end

      # Rails casts such a value through its text (`Helpers::Mutable#cast`): the record's own copy, as its row reads.
      def __cast_dyn_value(name, value)
        return value if value.nil? || !__held_dyn_column_names.include?(name)
        meta = __dyn_column_by_name(name)
        __decode_dyn_value(meta, __encode_dyn_value(meta, value))
      end

      def __encode_pg_array(arr)
        elems = arr.map do |v|
          if v.nil?
            "NULL"
          elsif v.is_a?(Integer) || v.is_a?(Float) || v == true || v == false
            v.to_s
          else
            escaped = v.to_s.gsub("\\") { "\\\\" }.gsub('"') { '\\"' }
            "\"#{escaped}\""
          end
        end
        "{#{elems.join(",")}}"
      end

      def __encode_dyn_value(meta, value)
        return nil if value.nil?
        return RoundhouseJsonColumn.dump_hstore(value) if meta[:type] == :hstore
        if value.is_a?(Array) && meta[:pg] && meta[:sql_type].to_s.downcase.end_with?("[]")
          return __encode_pg_array(value)
        end
        return RoundhouseJsonColumn.dump(value) if value.is_a?(Hash) || value.is_a?(Array)
        case meta[:type]
        when :boolean
          truthy = !(value == false || value == 0 || value == "0" || value == "f" || value == "false")
          meta[:pg] ? truthy : (truthy ? 1 : 0)
        when :json, :jsonb
          RoundhouseJsonColumn.dump(value)
        when :datetime, :time
          value.is_a?(Time) ? ActiveSupport.format_db_time(value) : value
        else
          value
        end
      end

      def __parse_sqlite_default(meta)
        raw = meta[:default_raw]
        return nil if raw.nil?
        if meta[:pg]
          parsed = Connection.parse_pg_column_default(raw)
          return nil if parsed.nil?
          sql_t = meta[:sql_type].to_s.downcase
          if sql_t.end_with?("[]")
            return parsed == "{}" ? [] : nil
          end
          return case meta[:type]
          when :boolean
            __decode_dyn_value(meta, parsed)
          when :integer
            parsed.to_i
          when :float, :decimal
            parsed.to_f
          when :json, :jsonb
            begin
              JSON.parse(parsed)
            rescue StandardError
              parsed
            end
          else
            __decode_dyn_value(meta, parsed)
          end
        end
        text = raw.to_s
        return nil if text.casecmp("NULL") == 0
        if text.length >= 2 && text.start_with?("'") && text.end_with?("'")
          unquoted = text[1..-2].gsub("''", "'")
          return __decode_dyn_value(meta, unquoted)
        end
        case meta[:type]
        when :boolean
          __decode_dyn_value(meta, text)
        when :integer
          text.to_i
        when :float, :decimal
          text.to_f
        else
          __decode_dyn_value(meta, text)
        end
      end

      def _hydrate_all(sql)
        records = []
        ActiveRecord.adapter.each_row(sql) { |row| records << instantiate(row) }
        records
      end

      def instantiate(row)
        rec = allocate
        rec.__init_hydrated_dyn!
        meta_by_name = {}
        __dyn_columns_meta.each { |c| meta_by_name[c[:name]] = c }
        row.each do |k, v|
          key = k.to_s
          meta = meta_by_name[key]
          rec.__set_dyn_attr_raw(key, meta ? __decode_dyn_value(meta, v) : v)
        end
        rec.mark_persisted!
        rec._note_hydrated
        rec
      end

      def belongs_to(name, class_name: nil, foreign_key: nil, **_opts)
        assoc = name.to_s
        fk = (foreign_key || "#{assoc}_id").to_s
        target_name = class_name ? class_name.to_s : assoc.split("_").map(&:capitalize).join
        define_method(assoc) do
          val = @__dyn_attrs[fk]
          return nil if val.nil?
          klass = Object.const_get(target_name)
          klass.find_by(id: val)
        end
        define_method("#{assoc}=") do |record|
          @__dyn_attrs[fk] = record.nil? ? nil : (record.respond_to?(:id) ? record.id : record)
        end
      end

      def has_many(name, _scope = nil, class_name: nil, foreign_key: nil, **_opts)
        assoc = name.to_s
        default_fk = "#{self.name.to_s.split("::").last.gsub(/([A-Z]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').downcase}_id"
        fk = (foreign_key || default_fk).to_s
        target_name = if class_name
          class_name.to_s
        else
          ActiveSupport::Inflector.singularize(assoc).split("_").map(&:capitalize).join
        end
        define_method(assoc) do
          klass = Object.const_get(target_name)
          ActiveRecord::Relation.new(klass).where(fk.to_sym => id)
        end
      end
    end

    module InstanceMethods
      def initialize(attrs = {})
        super()
        @__dyn_attrs = {}
        self.class.__dyn_columns_meta.each do |meta|
          @__dyn_attrs[meta[:name]] = self.class.__parse_sqlite_default(meta)
        end
        if attrs.is_a?(Hash)
          attrs.each do |k, v|
            setter = :"#{k}="
            if respond_to?(setter) && !@__dyn_attrs.key?(k.to_s)
              public_send(setter, v)
            else
              self[k] = v
            end
          end
        end
      end

      def __init_hydrated_dyn!
        @errors = []
        @error_details = []
        @id_previously_changed = false
        @persisted = false
        @destroyed = false
        @__dyn_attrs = {}
      end

      def __set_dyn_attr_raw(key, value)
        @__dyn_attrs[key] = value
      end

      def [](key)
        @__dyn_attrs[key.to_s]
      end

      def []=(key, value)
        @__dyn_attrs[key.to_s] = self.class.__cast_dyn_value(key.to_s, value)
      end

      def has_attribute?(name)
        @__dyn_attrs.key?(name.to_s)
      end

      def attributes
        @__dyn_attrs.dup
      end

      # Not the held object itself: a change made in place would be the baseline's too.
      def _attributes_snapshot
        snap = super
        self.class.__held_dyn_column_names.each { |name| snap[name] = self.class.__cast_dyn_value(name, snap[name]) if snap.key?(name) }
        snap
      end

      def _reread_held_columns
        self.class.__held_dyn_column_names.each { |name| self[name] = @__dyn_attrs[name] if @__dyn_attrs.key?(name) }
        nil
      end

      def _clear_key_for_dup
        @__dyn_attrs = _attributes_snapshot.transform_values(&:dup)
        @__dyn_attrs[self.class.primary_key] = nil
        nil
      end

      def _clear_for_dup
        %w[created_at created_on updated_at updated_on].each { |name| @__dyn_attrs[name] = nil if @__dyn_attrs.key?(name) }
        nil
      end

      def id
        @__dyn_attrs[self.class.primary_key]
      end

      def id=(value)
        @__dyn_attrs[self.class.primary_key] = value
      end

      def stamps_timestamps?
        cols = self.class.schema_columns
        cols.include?(:created_at) || cols.include?(:updated_at)
      end

      def fill_timestamps(creating)
        now = ActiveSupport.db_now
        cols = self.class.schema_columns
        @__dyn_attrs["created_at"] = now if creating && cols.include?(:created_at) && @__dyn_attrs["created_at"].nil?
        @__dyn_attrs["updated_at"] = now if cols.include?(:updated_at)
        nil
      end

      def _adapter_insert
        conn = ActiveRecord::Base.connection
        pk = self.class.primary_key
        cols = []
        vals = []
        self.class.__dyn_columns_meta.each do |meta|
          cname = meta[:name]
          val = @__dyn_attrs[cname]
          next if cname == pk && val.nil?
          cols << Connection.quote_identifier(cname)
          vals << conn.quote(self.class.__encode_dyn_value(meta, val))
        end
        sql = "INSERT INTO #{self.class._table_sql} (#{cols.join(", ")}) VALUES (#{vals.join(", ")})"
        ActiveRecord.adapter.execute_ddl(sql)
        pk_val = @__dyn_attrs[pk]
        pk_val.nil? ? Db.last_insert_rowid : pk_val
      end

      def _adapter_update
        conn = ActiveRecord::Base.connection
        pk = self.class.primary_key
        only = @__write_only
        assignments = []
        self.class.__dyn_columns_meta.each do |meta|
          cname = meta[:name]
          next if cname == pk
          next if only && !only.include?(cname)
          next unless @__dyn_attrs.key?(cname)
          assignments << "#{Connection.quote_identifier(cname)} = #{conn.quote(self.class.__encode_dyn_value(meta, @__dyn_attrs[cname]))}"
        end
        return if assignments.empty?
        sql = "UPDATE #{self.class._table_sql} SET #{assignments.join(", ")} WHERE #{Connection.quote_identifier(pk)} = #{conn.quote(@__dyn_attrs[pk])}"
        ActiveRecord.adapter.execute_ddl(sql)
        nil
      end

      def _adapter_reload
        conn = ActiveRecord::Base.connection
        pk = self.class.primary_key
        sql = "SELECT #{self.class._columns_sql} FROM #{self.class._table_sql} WHERE #{Connection.quote_identifier(pk)} = #{conn.quote(@__dyn_attrs[pk])} LIMIT 1"
        rows = ActiveRecord.adapter.select_rows(sql)
        raise RecordNotFound, "Couldn't find #{self.class.name} with '#{pk}'=#{@__dyn_attrs[pk]}" if rows.empty?
        meta_by_name = {}
        self.class.__dyn_columns_meta.each { |c| meta_by_name[c[:name]] = c }
        rows[0].each do |k, v|
          key = k.to_s
          meta = meta_by_name[key]
          @__dyn_attrs[key] = meta ? self.class.__decode_dyn_value(meta, v) : v
        end
        _note_reloaded
        self
      end

      def _adapter_delete
        conn = ActiveRecord::Base.connection
        pk = self.class.primary_key
        sql = "DELETE FROM #{self.class._table_sql} WHERE #{Connection.quote_identifier(pk)} = #{conn.quote(@__dyn_attrs[pk])}"
        ActiveRecord.adapter.execute_ddl(sql)
        nil
      end
    end
  end

  class Base
    @@__cruby_reset_tables = {}

    def self.__cruby_table_reset?(tbl)
      !tbl.nil? && @@__cruby_reset_tables[tbl.to_s] == true
    end

    def self.__cruby_clear_local_column_metadata
      @__rh_column_defaults = nil
      @__cruby_schema_column_names = nil
      @__cruby_column_names_reset = true
      @__cruby_schema_col_set = nil
      @__cruby_schema_non_pk_pairs = nil
      nil
    end

    def self.reset_column_information
      __cruby_clear_local_column_metadata
      tbl = (table_name.to_s if respond_to?(:table_name) && !table_name.nil?)
      if tbl && !tbl.empty?
        @@__cruby_reset_tables[tbl] = true
        if respond_to?(:descendants)
          descendants.each do |sub|
            sub_tbl = (sub.table_name.to_s if sub.respond_to?(:table_name) && !sub.table_name.nil?)
            sub.__cruby_clear_local_column_metadata if sub_tbl == tbl
          end
        end
      end
      nil
    end

    def self.table_name=(name)
      @__dynamic_table_name = name.to_s
      if instance_method(:_adapter_insert).owner == ActiveRecord::Base
        unless singleton_class.ancestors.include?(DynamicTableModel::ClassMethods)
          extend(DynamicTableModel::ClassMethods)
          include(DynamicTableModel::InstanceMethods)
        end
        __cruby_clear_local_column_metadata
      end
      ActiveRecord::Base._cruby_invalidate_table_cache! if ActiveRecord::Base.respond_to?(:_cruby_invalidate_table_cache!)
      @__dynamic_table_name
    end

    # Rails' `ActiveRecord::AttributeMethods#values_at`: evaluates each
    # named attribute/method and returns their values in order.
    def values_at(*methods)
      methods.flatten.map { |method| public_send(method) }
    end
  end

  # When a migration drops or alters columns on a statically compiled model
  # table and calls `Model.reset_column_information`, the model's generated
  # `_adapter_reload` SQL still lists compile-time columns. Fall back to
  # querying only live `PRAGMA table_info` columns and hydrating them back
  # onto `self` (setting dropped columns to nil).
  module ResetTableDynamicReload
    def reload(options = nil)
      klass = self.class
      if klass.respond_to?(:__cruby_table_reset?) && klass.respond_to?(:table_name) &&
         klass.respond_to?(:schema_columns) && !klass.schema_columns.empty? &&
         klass.__cruby_table_reset?(klass.table_name)
        live = ActiveRecord::Base.connection.column_names(klass.table_name)
        schema_names = klass.schema_columns.map(&:to_s)
        missing = schema_names - live
        unless missing.empty?
          present = schema_names & live
          pk = klass.respond_to?(:primary_key) ? klass.primary_key.to_s : "id"
          pk_val = public_send(pk)
          cols_sql = present.map { |c| Connection.quote_identifier(c) }.join(", ")
          sql = "SELECT #{cols_sql} FROM #{Connection.quote_identifier(klass.table_name)} WHERE #{Connection.quote_identifier(pk)} = #{ActiveRecord::Base.connection.quote(pk_val)} LIMIT 1"
          rows = ActiveRecord.adapter.select_rows(sql)
          raise RecordNotFound, "Couldn't find #{klass.name} with '#{pk}'=#{pk_val}" if rows.empty?
          fresh = klass.instantiate(rows[0])
          instance_variables.each do |iv|
            s = iv.to_s
            instance_variable_set(iv, false) if s.end_with?("_loaded")
          end
          present.each do |c|
            for iv in [:"@#{c}", :"@#{c}_raw", :"@#{c}_before_type_cast"]
              if fresh.instance_variable_defined?(iv)
                instance_variable_set(iv, fresh.instance_variable_get(iv))
              end
            end
          end
          missing.each do |c|
            for iv in [:"@#{c}", :"@#{c}_raw", :"@#{c}_before_type_cast"]
              instance_variable_set(iv, nil) if instance_variable_defined?(iv)
            end
          end
          _note_reloaded
          return self
        end
      end
      super
    end
  end
  Base.prepend(ResetTableDynamicReload)

  class SchemaMigration
    TABLE_NAME = "schema_migrations"

    attr_reader :pool

    def initialize(pool = nil)
      @pool = pool
    end

    def _conn
      (@pool && @pool.respond_to?(:connection)) ? @pool.connection : ActiveRecord::Base.connection
    end

    def table_name
      TABLE_NAME
    end

    def table_exists?
      _conn.table_exists?(TABLE_NAME)
    end

    def create_table
      return if table_exists?
      _conn.execute(
        "CREATE TABLE IF NOT EXISTS \"#{TABLE_NAME}\" (\"version\" varchar NOT NULL PRIMARY KEY)"
      )
    end

    def versions
      return [] unless table_exists?
      _conn
        .select_rows("SELECT version FROM \"#{TABLE_NAME}\" ORDER BY version")
        .map { |row| row[0].to_s }
    end

    def integer_versions
      versions.map(&:to_i)
    end

    def create_version(version)
      create_table
      v = version.to_s
      conn = _conn
      conn.execute("INSERT OR IGNORE INTO \"#{TABLE_NAME}\" (\"version\") VALUES (#{conn.quote(v)})")
      v
    end

    def delete_version(version)
      return unless table_exists?
      conn = _conn
      conn.execute("DELETE FROM \"#{TABLE_NAME}\" WHERE \"version\" = #{conn.quote(version.to_s)}")
    end
  end

  class MigrationProxy
    attr_reader :name, :version, :filename

    def initialize(name, version, filename)
      @name = name
      @version = version.to_i
      @filename = filename
    end

    def migration
      @migration ||= begin
        require @filename
        klass = Object.const_get(@name)
        klass.new(@name, @version)
      end
    end

    def disable_ddl_transaction
      migration.disable_ddl_transaction
    end

    def migrate(direction)
      migration.migrate(direction)
    end
  end

  class MigrationContext
    FILENAME_PATTERN = /\A(\d+)_([_a-z0-9]+)(?:\.[_a-z0-9]+)?\.rb\z/i

    attr_reader :migrations_paths, :schema_migration

    def initialize(migrations_paths = nil, schema_migration = nil)
      default_paths = if defined?(Rails) && Rails.respond_to?(:root)
        [Rails.root.join("db/migrate").to_s]
      else
        ["db/migrate"]
      end
      @migrations_paths = Array(migrations_paths || default_paths).map { |p| File.expand_path(p.to_s) }
      @schema_migration = schema_migration || SchemaMigration.new
    end

    def migrations
      entries = []
      @migrations_paths.each do |dir|
        next unless File.directory?(dir)
        Dir.children(dir).sort.each do |file|
          m = FILENAME_PATTERN.match(file)
          next unless m
          version = m[1].to_i
          class_name = m[2].split("_").map(&:capitalize).join
          entries << MigrationProxy.new(class_name, version, File.join(dir, file))
        end
      end
      entries.sort_by(&:version)
    end

    def get_all_versions
      @schema_migration.integer_versions
    end

    def run(direction, version)
      target = version.to_i
      proxy = migrations.find { |m| m.version == target }
      raise ArgumentError, "No migration with version number #{target}" if proxy.nil?
      dir = direction.to_sym
      @schema_migration.create_table
      done = get_all_versions
      return proxy if dir == :up && done.include?(target)
      return proxy if dir == :down && !done.include?(target)
      run_one(proxy, dir)
    end

    def up(target_version = nil)
      @schema_migration.create_table
      done = get_all_versions
      migrations.each do |proxy|
        break if target_version && proxy.version > target_version.to_i
        next if done.include?(proxy.version)
        run_one(proxy, :up)
      end
    end

    def down(target_version = nil)
      @schema_migration.create_table
      done = get_all_versions
      migrations.reverse_each do |proxy|
        break if target_version && proxy.version <= target_version.to_i
        next unless done.include?(proxy.version)
        run_one(proxy, :down)
      end
    end

    def migrate(target_version = nil)
      return up(target_version) if target_version.nil?
      current = get_all_versions.max || 0
      target_version.to_i < current ? down(target_version) : up(target_version)
    end

    private

    def run_one(proxy, direction)
      mig = proxy.migration
      pool = @schema_migration.respond_to?(:pool) ? @schema_migration.pool : nil
      conn = (pool && pool.respond_to?(:connection)) ? pool.connection : ActiveRecord::Base.connection
      mig.connection = conn if mig.respond_to?(:connection=)
      run_body = -> {
        execute_step = -> {
          mig.migrate(direction)
          if direction == :up
            @schema_migration.create_version(proxy.version)
          else
            @schema_migration.delete_version(proxy.version)
          end
        }
        if mig.disable_ddl_transaction || conn.transaction_open?
          execute_step.call
        elsif pool && pool.respond_to?(:transaction)
          pool.transaction { execute_step.call }
        else
          ActiveRecord::Base.transaction { execute_step.call }
        end
      }
      if pool && pool.respond_to?(:with_active_db)
        pool.with_active_db(&run_body)
      else
        run_body.call
      end
      proxy
    end
  end

  module ConnectionAdapters
    class DbPool
      def schema_migration
        @schema_migration ||= ActiveRecord::SchemaMigration.new(self)
      end

      def migration_context
        ActiveRecord::MigrationContext.new(nil, schema_migration)
      end

      def _reset_schema_migration!
        @schema_migration = nil
      end
    end
  end

  module Tasks
    module DatabaseTasks
      def self.migration_class
        @migration_class || ActiveRecord::Base
      end
    end
  end

  class Schema
    class Definition
      def initialize(connection)
        @connection = connection
      end

      def method_missing(name, *args, **kwargs, &block)
        if @connection.respond_to?(name)
          kwargs.empty? ? @connection.public_send(name, *args, &block) : @connection.public_send(name, *args, **kwargs, &block)
        else
          super
        end
      end

      def respond_to_missing?(name, include_private = false)
        @connection.respond_to?(name) || super
      end
    end

    def self.[](_version)
      self
    end

    def self.define(version: nil, **_opts, &block)
      mig_class = ActiveRecord::Tasks::DatabaseTasks.migration_class
      conn = mig_class.connection
      Definition.new(conn).instance_eval(&block) if block
      if version
        ver_str = version.to_s.delete("_")
        sm = mig_class.connection_pool.schema_migration
        sm.create_version(ver_str)
        if defined?(ActiveRecord::Tasks::DatabaseTasks)
          paths = ActiveRecord::Tasks::DatabaseTasks.respond_to?(:migrations_paths) ? Array(ActiveRecord::Tasks::DatabaseTasks.migrations_paths) : []
          paths = ["db/migrate"] if paths.empty?
          target_int = ver_str.to_i
          paths.each do |dir|
            next unless dir && Dir.exist?(dir.to_s)
            Dir.glob(File.join(dir.to_s, "*.rb")).sort.each do |path|
              if (m = File.basename(path).match(/\A(\d+)_/))
                fver = m[1]
                sm.create_version(fver) if fver.to_i <= target_int
              end
            end
          end
        end
      end
      nil
    end
  end

  # Extend `DatabaseTasks.load_ruby_schema` on CRuby so `db:schema:load` can
  # load full `SchemaDumper.dump` output (`t.index`, `t.check_constraint`,
  # `primary_key:`, `precision:`/`scale:`/`limit:`, decimal/float/json defaults,
  # and top-level `add_foreign_key`), while keeping two-phase plan-before-execute
  # validation so unsupported statements (such as `id: :uuid`) still raise
  # `"unsupported schema statement"` before mutating the database.
  module Tasks
    module DatabaseTasks
      module CrubySchemaReaderExt
        SUPPORTED_TYPES = %w[
          integer bigint primary_key string text boolean float decimal
          binary blob datetime timestamp date time json jsonb hstore
        ].freeze

        def load_ruby_schema(text)
          lines = text.split("\n")
          version = ""
          actions = []
          i = 0
          while i < lines.length
            raw = lines[i]
            i += 1
            next if raw.nil?
            line = raw.strip
            next if line.empty? || line.start_with?("#")
            found = respond_to?(:version_token) ? version_token(line) : _cruby_version_token(line)
            version = found unless found.empty?
            if line.start_with?("create_table")
              i = _cruby_plan_create_table(lines, i - 1, actions)
              next
            end
            if line.start_with?("add_foreign_key ")
              actions << _cruby_plan_add_foreign_key(line)
              next
            end
            if line.start_with?("add_index ")
              actions << _cruby_plan_add_index(line)
              next
            end
            if line.start_with?("enable_extension ")
              actions << [:enable_extension, _cruby_unquote(line.sub(/\Aenable_extension\s+/, ""))]
              next
            end
            next if line == "end" || line.start_with?("ActiveRecord::Schema") || line.include?(".define")
            raise "unsupported schema statement: #{line}"
          end

          conn = ActiveRecord::Base.connection
          actions.each do |act|
            case act[0]
            when :sql
              conn.execute(act[1])
            when :add_index
              conn.add_index(act[1], act[2], **act[3])
            when :enable_extension
              conn.enable_extension(act[1])
            when :add_foreign_key
              conn.add_foreign_key(act[1], act[2], **act[3])
            end
          end
          if respond_to?(:ensure_schema_migrations)
            ensure_schema_migrations
          elsif !conn.table_exists?("schema_migrations")
            conn.execute("CREATE TABLE \"schema_migrations\" (\"version\" varchar NOT NULL PRIMARY KEY)")
          end
          unless version.empty?
            if respond_to?(:record_version)
              record_version(version)
            else
              conn.execute("INSERT OR IGNORE INTO \"schema_migrations\" (\"version\") VALUES (#{conn.quote(version)})")
            end
            if respond_to?(:assume_migrated_upto_version)
              assume_migrated_upto_version(version)
            else
              paths = respond_to?(:migrations_paths) ? Array(migrations_paths) : []
              paths = ["db/migrate"] if paths.empty?
              target_int = version.to_i
              paths.each do |dir|
                next unless dir && Dir.exist?(dir.to_s)
                Dir.glob(File.join(dir.to_s, "*.rb")).sort.each do |path|
                  if (m = File.basename(path).match(/\A(\d+)_/)) && m[1].to_i <= target_int
                    conn.execute("INSERT OR IGNORE INTO \"schema_migrations\" (\"version\") VALUES (#{conn.quote(m[1])})")
                  end
                end
              end
            end
          end
          nil
        end

        private

        def _cruby_version_token(line)
          return "" unless (m = line.match(/version:\s*([0-9_]+)/))
          m[1].delete("_")
        end

        def _cruby_ident?(text)
          text.is_a?(String) && text.match?(/\A[a-zA-Z_][a-zA-Z0-9_]*\z/)
        end

        def _cruby_unquote(tok)
          s = tok.to_s.strip
          if (s.start_with?("\"") && s.end_with?("\"")) || (s.start_with?("'") && s.end_with?("'"))
            inner = s[1..-2]
            s.start_with?("\"") ? inner.gsub("\\\"", "\"").gsub("\\\\", "\\") : inner.gsub("\\'", "'").gsub("\\\\", "\\")
          elsif s.start_with?(":")
            s[1..]
          else
            s
          end
        end

        def _cruby_split_args(str)
          parts = []
          cur = +""
          depth = 0
          in_quote = nil
          esc = false
          str.each_char do |ch|
            if esc
              cur << ch
              esc = false
            elsif in_quote
              cur << ch
              if ch == "\\"
                esc = true
              elsif ch == in_quote
                in_quote = nil
              end
            elsif ch == "\"" || ch == "'"
              in_quote = ch
              cur << ch
            elsif ch == "[" || ch == "(" || ch == "{"
              depth += 1
              cur << ch
            elsif ch == "]" || ch == ")" || ch == "}"
              depth -= 1
              cur << ch
            elsif ch == "," && depth == 0
              parts << cur.strip
              cur = +""
            else
              cur << ch
            end
          end
          parts << cur.strip unless cur.strip.empty?
          parts
        end

        def _cruby_parse_string_array(tok)
          s = tok.to_s.strip
          if s.start_with?("[") && s.end_with?("]")
            _cruby_split_args(s[1..-2]).map { |item| _cruby_unquote(item) }
          else
            [_cruby_unquote(s)]
          end
        end

        def _cruby_parse_order(raw)
          return _cruby_unquote(raw).to_sym unless raw.start_with?("{")
          _cruby_parse_kwargs(_cruby_split_args(raw[1..-2])).transform_values { |direction| _cruby_unquote(direction).to_sym }
        end

        def _cruby_parse_kwargs(parts)
          opts = {}
          parts.each do |part|
            if (m = part.match(/\A([a-zA-Z_][a-zA-Z0-9_]*):\s*(.+)\z/))
              opts[m[1].to_sym] = m[2].strip
            else
              raise "unsupported schema statement: #{part}"
            end
          end
          opts
        end

        def _cruby_sql_type_with_opts(type_name, opts, postgresql: false)
          raise "unsupported column type #{type_name}" unless SUPPORTED_TYPES.include?(type_name)
          base = case type_name
          when "integer", "primary_key"
            opts[:limit] ? "integer(#{opts[:limit].to_i})" : "integer"
          when "bigint"
            postgresql ? "bigint" : "integer(8)"
          when "string"
            if postgresql
              opts[:limit] ? "character varying(#{opts[:limit].to_i})" : "character varying"
            else
              opts[:limit] ? "varchar(#{opts[:limit].to_i})" : "varchar"
            end
          when "text" then "text"
          when "boolean" then "boolean"
          when "float" then postgresql ? "double precision" : "float"
          when "decimal"
            if opts[:precision] && opts[:scale]
              "decimal(#{opts[:precision].to_i},#{opts[:scale].to_i})"
            elsif opts[:precision]
              "decimal(#{opts[:precision].to_i})"
            else
              "decimal"
            end
          when "binary", "blob" then postgresql ? "bytea" : "blob"
          when "datetime", "timestamp" then postgresql ? "timestamp without time zone" : "datetime"
          when "date" then "date"
          when "time" then "time"
          when "jsonb" then postgresql ? "jsonb" : "json"
          when "json" then "json"
          when "hstore" then "hstore"
          end
          if opts[:array] == "true"
            postgresql ? "#{base}[]" : "text"
          else
            base
          end
        end

        def _cruby_pg_array_literal(arr)
          elems = arr.map do |v|
            if v.nil?
              "NULL"
            elsif v.is_a?(Integer) || v.is_a?(Float) || v == true || v == false
              v.to_s
            else
              escaped = v.to_s.gsub("\\") { "\\\\" }.gsub('"') { '\\"' }
              "\"#{escaped}\""
            end
          end
          "{#{elems.join(",")}}"
        end

        def _cruby_default_sql(raw, postgresql: false, array: false, hstore: false)
          return nil if raw.nil? || raw.empty? || raw == "nil"
          if raw == "true"
            postgresql ? "TRUE" : "1"
          elsif raw == "false"
            postgresql ? "FALSE" : "0"
          elsif (raw.start_with?("\"") && raw.end_with?("\"")) || (raw.start_with?("'") && raw.end_with?("'"))
            "'#{_cruby_unquote(raw).gsub("'", "''")}'"
          elsif (lambda_body = raw.match(/\A->\s*\{\s*((["']).*\2)\s*\}\z/m))
            expression = _cruby_unquote(lambda_body[1])
            expression.match?(/\A\w+\(.*\)\z/m) ? "(#{expression})" : expression
          elsif raw.match?(/\A[+-]?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\z/)
            raw
          elsif (raw.start_with?("{") && raw.end_with?("}")) || (raw.start_with?("[") && raw.end_with?("]"))
            parsed = _cruby_parse_structured_literal(raw)
            if postgresql && array && parsed.is_a?(Array)
              "'#{_cruby_pg_array_literal(parsed).gsub("'", "''")}'"
            elsif hstore
              "'#{RoundhouseJsonColumn.dump_hstore(parsed).gsub("'", "''")}'"
            else
              "'#{JSON.generate(parsed).gsub("'", "''")}'"
            end
          else
            raise "unsupported column default #{raw}"
          end
        end

        def _cruby_parse_structured_literal(raw)
          state = [raw, 0]
          val = _cruby_parse_lit_value(state)
          _cruby_skip_ws(state)
          raise "unsupported column default #{raw}" unless state[1] == raw.length
          val
        end

        def _cruby_skip_ws(state)
          s, pos = state
          pos += 1 while pos < s.length && s[pos].ord <= 32
          state[1] = pos
        end

        def _cruby_parse_lit_value(state)
          _cruby_skip_ws(state)
          s = state[0]
          pos = state[1]
          raise "unsupported column default #{s}" if pos >= s.length
          ch = s[pos]
          case ch
          when "{"
            state[1] = pos + 1
            out = {}
            _cruby_skip_ws(state)
            if state[1] < s.length && s[state[1]] == "}"
              state[1] += 1
              return out
            end
            loop do
              _cruby_skip_ws(state)
              cur = state[1]
              if (km = s[cur..].match(/\A([A-Za-z_][A-Za-z0-9_]*):\s*/))
                key = km[1]
                state[1] = cur + km[0].length
                out[key] = _cruby_parse_lit_value(state)
              else
                key = _cruby_parse_lit_value(state)
                _cruby_skip_ws(state)
                if s[state[1], 2] == "=>"
                  state[1] += 2
                elsif s[state[1]] == ":"
                  state[1] += 1
                else
                  raise "unsupported column default #{s}"
                end
                out[key.to_s] = _cruby_parse_lit_value(state)
              end
              _cruby_skip_ws(state)
              if s[state[1]] == ","
                state[1] += 1
                _cruby_skip_ws(state)
                if s[state[1]] == "}"
                  state[1] += 1
                  return out
                end
              elsif s[state[1]] == "}"
                state[1] += 1
                return out
              else
                raise "unsupported column default #{s}"
              end
            end
          when "["
            state[1] = pos + 1
            out = []
            _cruby_skip_ws(state)
            if state[1] < s.length && s[state[1]] == "]"
              state[1] += 1
              return out
            end
            loop do
              out << _cruby_parse_lit_value(state)
              _cruby_skip_ws(state)
              if s[state[1]] == ","
                state[1] += 1
                _cruby_skip_ws(state)
                if s[state[1]] == "]"
                  state[1] += 1
                  return out
                end
              elsif s[state[1]] == "]"
                state[1] += 1
                return out
              else
                raise "unsupported column default #{s}"
              end
            end
          when '"', "'"
            _cruby_parse_lit_string(state)
          when ":"
            state[1] = pos + 1
            if state[1] < s.length && (s[state[1]] == '"' || s[state[1]] == "'")
              _cruby_parse_lit_string(state)
            elsif (sm = s[state[1]..].match(/\A([A-Za-z_][A-Za-z0-9_]*)/))
              state[1] += sm[1].length
              sm[1]
            else
              raise "unsupported column default #{s}"
            end
          else
            rest = s[pos..]
            if (nm = rest.match(/\A(-?\d+\.\d+(?:[eE][+-]?\d+)?)/))
              state[1] = pos + nm[1].length
              nm[1].to_f
            elsif (im = rest.match(/\A(-?\d+)/))
              state[1] = pos + im[1].length
              im[1].to_i
            elsif rest.match?(/\Atrue(?![A-Za-z0-9_])/)
              state[1] = pos + 4
              true
            elsif rest.match?(/\Afalse(?![A-Za-z0-9_])/)
              state[1] = pos + 5
              false
            elsif rest.match?(/\Anil(?![A-Za-z0-9_])/)
              state[1] = pos + 3
              nil
            elsif rest.match?(/\Anull(?![A-Za-z0-9_])/)
              state[1] = pos + 4
              nil
            else
              raise "unsupported column default #{s}"
            end
          end
        end

        def _cruby_parse_lit_string(state)
          s = state[0]
          pos = state[1]
          quote = s[pos]
          pos += 1
          out = +""
          while pos < s.length
            ch = s[pos]
            if ch == "\\" && pos + 1 < s.length
              nxt = s[pos + 1]
              if quote == "'"
                out << (nxt == "'" || nxt == "\\" ? nxt : "\\#{nxt}")
                pos += 2
              else
                case nxt
                when '"' then out << '"'; pos += 2
                when "\\" then out << "\\"; pos += 2
                when "/" then out << "/"; pos += 2
                when "n" then out << "\n"; pos += 2
                when "r" then out << "\r"; pos += 2
                when "t" then out << "\t"; pos += 2
                when "b" then out << "\b"; pos += 2
                when "f" then out << "\f"; pos += 2
                when "u"
                  hex = s[pos + 2, 4]
                  raise "unsupported column default #{s}" unless hex&.match?(/\A[0-9a-fA-F]{4}\z/)
                  out << [hex.to_i(16)].pack("U")
                  pos += 6
                else
                  out << nxt
                  pos += 2
                end
              end
            elsif ch == quote
              state[1] = pos + 1
              return out
            else
              out << ch
              pos += 1
            end
          end
          raise "unsupported column default #{s}"
        end

        def _cruby_plan_create_table(lines, index, actions)
          header = lines[index].to_s.strip
          body_header = header.sub(/\Acreate_table\s+/, "").sub(/\s+do\s*(?:\|[^|]*\|)?\s*\z/, "")
          args = _cruby_split_args(body_header)
          raise "unsupported schema statement: #{header}" if args.empty?
          table_name = _cruby_unquote(args[0])
          raise "unsupported sql identifier #{table_name}" unless _cruby_ident?(table_name)
          opts = _cruby_parse_kwargs(args[1..])

          cols = []
          constraints = []
          pending_indexes = []
          pk_cols = nil
          if opts.key?(:id)
            id_val = _cruby_unquote(opts[:id])
            if id_val == "false"
              pk_cols = _cruby_parse_string_array(opts[:primary_key]) if opts.key?(:primary_key)
            elsif %w[integer bigint primary_key].include?(id_val)
              cols << "id integer PRIMARY KEY"
            else
              raise "unsupported schema statement: #{header}"
            end
          elsif !opts.key?(:primary_key)
            cols << "id integer PRIMARY KEY"
          end
          # Not where `id:` has made that column the key already.
          if opts.key?(:primary_key) && cols.empty?
            pk_cols = _cruby_parse_string_array(opts[:primary_key])
          end

          index += 1
          while index < lines.length
            line = lines[index].to_s.strip
            index += 1
            next if line.empty? || line.start_with?("#")
            break if line == "end"
            raise "unsupported schema statement: #{line}" unless line.start_with?("t.")
            rest = line[2..].strip
            sp = rest.index(" ")
            raise "unsupported schema statement: #{line}" if sp.nil?
            kind = rest[0, sp]
            tail = rest[(sp + 1)..].strip
            if kind == "index"
              idx_args = _cruby_split_args(tail)
              raise "unsupported schema statement: #{line}" if idx_args.empty?
              idx_cols = _cruby_parse_string_array(idx_args[0])
              idx_raw_opts = _cruby_parse_kwargs(idx_args[1..])
              idx_opts = {}
              idx_opts[:name] = _cruby_unquote(idx_raw_opts[:name]) if idx_raw_opts[:name]
              idx_opts[:unique] = (idx_raw_opts[:unique] == "true") if idx_raw_opts.key?(:unique)
              idx_opts[:where] = _cruby_unquote(idx_raw_opts[:where]) if idx_raw_opts[:where]
              idx_opts[:order] = _cruby_parse_order(idx_raw_opts[:order]) if idx_raw_opts[:order]
              pending_indexes << [:add_index, table_name, idx_cols, idx_opts]
            elsif kind == "check_constraint"
              chk_args = _cruby_split_args(tail)
              raise "unsupported schema statement: #{line}" if chk_args.empty?
              expr = _cruby_unquote(chk_args[0])
              chk_opts = _cruby_parse_kwargs(chk_args[1..])
              if chk_opts[:name]
                cname = _cruby_unquote(chk_opts[:name])
                constraints << "CONSTRAINT #{ActiveRecord::Connection.quote_identifier(cname)} CHECK (#{expr})"
              else
                constraints << "CHECK (#{expr})"
              end
            else
              col_args = _cruby_split_args(tail)
              raise "unsupported schema statement: #{line}" if col_args.empty?
              col_name = _cruby_unquote(col_args[0])
              col_opts = _cruby_parse_kwargs(col_args[1..])
              pg = defined?(ActiveRecord::Base) && ActiveRecord::Base.connection.respond_to?(:postgresql_adapter?) && ActiveRecord::Base.connection.postgresql_adapter?
              sql_t = _cruby_sql_type_with_opts(kind, col_opts, postgresql: pg)
              def_sql = col_opts.key?(:default) ? _cruby_default_sql(col_opts[:default], postgresql: pg, array: col_opts[:array] == "true", hstore: kind == "hstore") : nil
              null_sql = col_opts[:null] == "false" ? " NOT NULL" : ""
              col_def = +"#{ActiveRecord::Connection.quote_identifier(col_name)} #{sql_t}"
              col_def << " DEFAULT #{def_sql}" if def_sql
              col_def << null_sql
              cols << col_def
            end
          end

          if pk_cols && !pk_cols.empty?
            constraints << "PRIMARY KEY (#{pk_cols.map { |c| ActiveRecord::Connection.quote_identifier(c) }.join(", ")})"
          end

          quoted = ActiveRecord::Connection.quote_identifier(table_name)
          actions << [:sql, "DROP TABLE IF EXISTS #{quoted}"] if opts.key?(:force)
          all_defs = cols + constraints
          actions << [:sql, "CREATE TABLE #{quoted} (#{all_defs.join(", ")})"]
          pending_indexes.each { |idx| actions << idx }
          index
        end

        def _cruby_plan_add_index(line)
          args = _cruby_split_args(line.sub(/\Aadd_index\s+/, ""))
          raise "unsupported schema statement: #{line}" if args.length < 2
          table_name = _cruby_unquote(args[0])
          idx_cols = _cruby_parse_string_array(args[1])
          raw_opts = _cruby_parse_kwargs(args[2..])
          idx_opts = {}
          idx_opts[:name] = _cruby_unquote(raw_opts[:name]) if raw_opts[:name]
          idx_opts[:unique] = (raw_opts[:unique] == "true") if raw_opts.key?(:unique)
          idx_opts[:where] = _cruby_unquote(raw_opts[:where]) if raw_opts[:where]
          idx_opts[:order] = _cruby_parse_order(raw_opts[:order]) if raw_opts[:order]
          [:add_index, table_name, idx_cols, idx_opts]
        end

        def _cruby_plan_add_foreign_key(line)
          args = _cruby_split_args(line.sub(/\Aadd_foreign_key\s+/, ""))
          raise "unsupported schema statement: #{line}" if args.length < 2
          from_table = _cruby_unquote(args[0])
          to_table = _cruby_unquote(args[1])
          raw_opts = _cruby_parse_kwargs(args[2..])
          fk_opts = {}
          fk_opts[:column] = _cruby_unquote(raw_opts[:column]) if raw_opts[:column]
          fk_opts[:primary_key] = _cruby_unquote(raw_opts[:primary_key]) if raw_opts[:primary_key]
          fk_opts[:on_update] = _cruby_unquote(raw_opts[:on_update]).to_sym if raw_opts[:on_update]
          fk_opts[:on_delete] = _cruby_unquote(raw_opts[:on_delete]).to_sym if raw_opts[:on_delete]
          [:add_foreign_key, from_table, to_table, fk_opts]
        end
      end

      singleton_class.prepend(CrubySchemaReaderExt)
    end
  end

  class SchemaDumper
    HEADER = <<~HEADER
      # This file is auto-generated from the current state of the database. Instead
      # of editing this file, please use the migrations feature of Active Record to
      # incrementally modify your database, and then regenerate this schema definition.
      #
      # This file is the source Rails uses to define your schema when running `bin/rails
      # db:schema:load`. When creating a new database, `bin/rails db:schema:load` tends to
      # be faster and is potentially less error prone than running all of your
      # migrations from scratch. Old migrations may fail to apply correctly if those
      # migrations use external dependencies or application code.
      #
      # It's strongly recommended that you check this file into your version control system.

    HEADER

    def self.dump(pool = ActiveRecord::Base.connection_pool, stream = $stdout)
      new(pool).dump(stream)
    end

    def initialize(pool)
      @pool = pool
    end

    def dump(stream)
      @pool.with_connection do |conn|
        version = latest_version(conn)
        stream.write(HEADER)
        schema_ver = if defined?(ActiveRecord::VERSION::MAJOR) && defined?(ActiveRecord::VERSION::MINOR)
          "#{ActiveRecord::VERSION::MAJOR}.#{ActiveRecord::VERSION::MINOR}"
        else
          "8.1"
        end
        if version
          stream.write("ActiveRecord::Schema[#{schema_ver}].define(version: #{format_version(version)}) do\n")
        else
          stream.write("ActiveRecord::Schema[#{schema_ver}].define do\n")
        end

        dump_extensions(conn, stream)
        tables = conn.tables
          .reject { |t| t == "schema_migrations" || t == "ar_internal_metadata" }

        all_fks = []
        tables.each_with_index do |table, idx|
          stream.write("\n") if idx > 0
          dump_table(conn, table, stream)
          all_fks.concat(conn.foreign_keys(table))
        end

        unless all_fks.empty?
          stream.write("\n")
          fk_lines = all_fks.map { |fk| format_foreign_key(fk) }.sort
          fk_lines.each { |line| stream.write("#{line}\n") }
        end

        stream.write("end\n")
      end
      stream
    end

    private

    def dump_extensions(conn, stream)
      extensions = conn.extensions.sort
      return if extensions.empty?
      stream.write("  # These are extensions that must be enabled in order to support this database\n")
      extensions.each { |extension| stream.write("  enable_extension #{extension.inspect}\n") }
      stream.write("\n")
    end

    def latest_version(conn)
      return nil unless conn.table_exists?("schema_migrations")
      versions = conn.select_rows("SELECT version FROM \"schema_migrations\"").map { |r| r[0].to_s.to_i }
      versions.max
    end

    def format_version(version)
      s = version.to_s
      if s.length == 14
        "#{s[0, 4]}_#{s[4, 2]}_#{s[6, 2]}_#{s[8, 6]}"
      else
        s
      end
    end

    def dump_table(conn, table, stream)
      pg = conn.postgresql_adapter?
      rows = conn.table_info_rows(table)
      pk_rows = rows.select { |r| r[5].to_i > 0 }.sort_by { |r| r[5].to_i }
      default_pk_types = pg ? %w[integer bigint bigserial serial] : %w[integer]
      has_default_id = pk_rows.length == 1 && pk_rows[0][1].to_s == "id" &&
        default_pk_types.include?(pk_rows[0][2].to_s.downcase)
      tbl_opts = +""
      if pk_rows.empty?
        tbl_opts << "id: false, "
      elsif !has_default_id
        if pk_rows.length == 1
          tbl_opts << "id: false, primary_key: #{pk_rows[0][1].to_s.inspect}, "
        else
          tbl_opts << "primary_key: #{pk_rows.map { |r| r[1].to_s }.inspect}, "
        end
      end
      tbl_opts << "force: :cascade"
      stream.write("  create_table #{table.inspect}, #{tbl_opts} do |t|\n")

      rows.each do |row|
        col_name = row[1].to_s
        next if has_default_id && col_name == "id"
        sql_type = row[2].to_s
        not_null = row[3].to_i != 0
        raw_default = row[4]
        type_sym, spec_opts = parse_sql_type(sql_type)
        opts = []
        opts << "limit: #{spec_opts[:limit]}" if spec_opts[:limit]
        opts << "precision: #{spec_opts[:precision]}" if spec_opts[:precision]
        opts << "scale: #{spec_opts[:scale]}" if spec_opts[:scale]
        if !raw_default.nil? && raw_default.to_s.casecmp("NULL") != 0
          formatted_default = format_default(raw_default, type_sym, postgresql: pg, array: spec_opts[:array] == true)
          opts << "default: #{formatted_default}" unless formatted_default.nil?
        end
        opts << "null: false" if not_null
        opts << "array: true" if spec_opts[:array]
        line = +"    t.#{type_sym} #{col_name.inspect}"
        line << ", #{opts.join(", ")}" unless opts.empty?
        stream.write("#{line}\n")
      end

      idx_lines = conn.indexes(table).map do |idx|
        cols_str = idx.columns.inspect
        parts = ["name: #{idx.name.inspect}"]
        parts << "unique: true" if idx.unique
        if idx.orders.is_a?(Symbol)
          parts << "order: #{idx.orders.inspect}"
        elsif !idx.orders.nil? && !idx.orders.empty?
          parts << "order: { #{idx.orders.map { |column, direction| "#{column}: #{direction.inspect}" }.join(", ")} }"
        end
        parts << "where: #{idx.where.inspect}" if idx.where && !idx.where.empty?
        "    t.index #{cols_str}, #{parts.join(", ")}"
      end.sort
      idx_lines.each { |line| stream.write("#{line}\n") }

      chk_lines = conn.check_constraints(table).map do |chk|
        parts = []
        parts << "name: #{chk.name.inspect}" if chk.name && !chk.name.empty?
        line = +"    t.check_constraint #{chk.expression.inspect}"
        line << ", #{parts.join(", ")}" unless parts.empty?
        line
      end.sort
      chk_lines.each { |line| stream.write("#{line}\n") }

      stream.write("  end\n")
    end

    def parse_sql_type(sql_type)
      t = sql_type.to_s.strip.downcase
      if t.end_with?("[]")
        base_sym, base_opts = parse_sql_type(t[0..-3])
        return [base_sym, base_opts.merge(array: true)]
      end
      opts = {}
      if (m = t.match(/\A(?:decimal|numeric)\s*\(\s*(\d+)\s*,\s*(\d+)\s*\)\z/))
        return [:decimal, { precision: m[1].to_i, scale: m[2].to_i }]
      elsif (m = t.match(/\A(?:decimal|numeric)\s*\(\s*(\d+)\s*\)\z/))
        return [:decimal, { precision: m[1].to_i }]
      elsif (m = t.match(/\A(?:varchar|character varying)\s*\(\s*(\d+)\s*\)\z/))
        return [:string, { limit: m[1].to_i }]
      elsif (m = t.match(/\Ainteger\s*\(\s*(\d+)\s*\)\z/))
        lim = m[1].to_i
        return lim == 8 ? [:bigint, {}] : [:integer, { limit: lim }]
      end
      sym = case t
      when "varchar", "string", /^character varying/, /^character\b/ then :string
      when "text" then :text
      when "integer", "int", "smallint", "serial" then :integer
      when "bigint", "bigserial" then :bigint
      when "float", "real", "double", "double precision" then :float
      when "decimal", "numeric" then :decimal
      when "boolean", "bool" then :boolean
      when "datetime", "timestamp", /^datetime/, /^timestamp/ then :datetime
      when "date" then :date
      when "time", /^time/ then :time
      when "jsonb" then :jsonb
      when "json" then :json
      when "hstore", /\.hstore\z/ then :hstore
      when "blob", "binary", "bytea" then :binary
      else :string
      end
      [sym, opts]
    end

    def parse_pg_array_default(val, type_sym)
      s = val.to_s.strip
      return nil unless s.start_with?("{") && s.end_with?("}")
      inner = s[1..-2]
      return [] if inner.empty?
      items = []
      i = 0
      len = inner.length
      while i < len
        return nil if inner[i] == "{" || inner[i] == "}"
        if inner[i] == '"'
          i += 1
          buf = +""
          while i < len
            ch = inner[i]
            if ch == "\\" && i + 1 < len
              buf << inner[i + 1]
              i += 2
            elsif ch == '"'
              i += 1
              break
            else
              buf << ch
              i += 1
            end
          end
          items << buf
          i += 1 if i < len && inner[i] == ","
        else
          comma = inner.index(",", i)
          raw_item = comma ? inner[i...comma] : inner[i..]
          return nil if raw_item.include?("{") || raw_item.include?("}")
          i = comma ? comma + 1 : len
          items << if raw_item.casecmp("NULL") == 0
            nil
          elsif type_sym == :integer || type_sym == :bigint
            raw_item.to_i
          elsif type_sym == :float
            raw_item.to_f
          elsif type_sym == :boolean
            %w[t true 1].include?(raw_item.downcase)
          else
            raw_item
          end
        end
      end
      items
    end

    def format_default(raw_default, type_sym, postgresql: false, array: false)
      expression = raw_default.to_s.strip
      if postgresql
        return nil if expression.empty? || expression.start_with?("nextval(") || expression.match?(/\ANULL(?:::.*)?\z/i)
        val = Connection.parse_pg_column_default(raw_default)
        if val.nil?
          return "-> { #{expression.inspect} }"
        end
        if array
          parsed = parse_pg_array_default(val, type_sym)
          return parsed.nil? ? "-> { #{expression.inspect} }" : parsed.inspect
        end
      else
        return "-> { #{expression.inspect} }" if expression.match?(/\A(?:\w+\(.*\)|CURRENT_(?:TIME|DATE|TIMESTAMP))\z/m)
        val = Connection.parse_column_default(raw_default)
      end
      case type_sym
      when :integer, :bigint
        val.to_i.inspect
      when :float
        val.to_f.inspect
      when :boolean
        (val == "1" || val == "t" || val == "true") ? "true" : "false"
      when :decimal
        s = val.to_s.strip
        if s.match?(/\A[+-]?\d+(?:\.\d+)?\z/)
          s.include?(".") ? s.inspect : "#{s}.0".inspect
        else
          s.inspect
        end
      when :json, :jsonb
        begin
          JSON.parse(val).inspect
        rescue StandardError
          val.inspect
        end
      when :hstore
        RoundhouseJsonColumn.load_hstore(val).inspect
      else
        val.inspect
      end
    end

    def format_foreign_key(fk)
      parts = []
      default_col = "#{ActiveSupport::Inflector.singularize(fk.to_table)}_id"
      col = fk.column.to_s
      pk = fk.primary_key.to_s
      parts << "column: #{col.inspect}" if !col.empty? && col != default_col
      parts << "primary_key: #{pk.inspect}" if !pk.empty? && pk != "id"
      parts << "on_update: #{fk.on_update.inspect}" if fk.on_update
      parts << "on_delete: #{fk.on_delete.inspect}" if fk.on_delete
      line = +"  add_foreign_key #{fk.from_table.inspect}, #{fk.to_table.inspect}"
      line << ", #{parts.join(", ")}" unless parts.empty?
      line
    end
  end

  # Route `SchemaCache` and `Base` schema introspection through `Connection`,
  # which dispatches to PostgreSQL `pg_catalog` on PG and `PRAGMA table_info`
  # on SQLite (replacing the SQLite-only `PRAGMA` defaults in shared `connection.rb`).
  class SchemaCache
    def initialize(connection = nil)
      @connection = connection
    end

    def columns_hash(table)
      (@connection || ActiveRecord::Base.connection).columns_hash(table)
    end

    def columns(table)
      (@connection || ActiveRecord::Base.connection).columns(table)
    end

    def data_source_exists?(table)
      (@connection || ActiveRecord::Base.connection).data_source_exists?(table)
    end

    def clear!
      nil
    end
  end

  class Base
    def self.table_exists?
      connection.data_source_exists?(table_name)
    end

    if singleton_class.method_defined?(:_shared_column_names)
      def self._shared_column_names
        connection.column_names(table_name)
      end
    else
      def self.column_names
        connection.column_names(table_name)
      end
    end

    if singleton_class.method_defined?(:_shared_columns_hash)
      def self._shared_columns_hash
        connection.columns_hash(table_name)
      end
    else
      def self.columns_hash
        connection.columns_hash(table_name)
      end

      def self.columns
        columns_hash.values
      end
    end
  end

  class Connection
    def pool
      defined?(@__rh_pool) && @__rh_pool ? @__rh_pool : ActiveRecord::ConnectionAdapters::DB_POOL
    end
  end

  module ConnectionAdapters
    class DbPool
      def db_config
        ActiveRecord::Tasks::DatabaseTasks.current_or_process_config
      end

      def connection
        ActiveRecord::Base.connection
      end

      def release_connection
        if defined?(Db)
          if Db.respond_to?(:empty_query_cache)
            Db.empty_query_cache
          elsif Db.respond_to?(:query_cache_enabled?) && Db.query_cache_enabled?
            Db.query_cache_end
            Db.query_cache_begin
          end
        end
        nil
      end
    end

    class SecondaryConnection < ActiveRecord::Connection
      def initialize(pool)
        super(-1, false)
        @__rh_pool = pool
      end

      def pool
        @__rh_pool
      end

      def raw_connection
        ActiveRecord::RawConnection.new(@__rh_pool)
      end

      def create_table(table, **opts, &block)
        Db.register_secondary_table(table.to_s, @__rh_pool) if defined?(Db) && Db.respond_to?(:register_secondary_table)
        @__rh_pool.with_active_db { super(table, **opts, &block) }
      end

      def transaction_open?
        @__rh_pool.transaction_open?
      end

      %i[
        execute exec_query exec_update exec_delete exec_insert
        select_rows select_all select_value select_values select_one
        data_source_exists? table_exists? columns column_names columns_hash
        indexes foreign_keys check_constraints
        drop_table rename_table change_table
        add_column remove_column rename_column change_column change_column_null change_column_default
        add_index remove_index rename_index index_exists?
        add_columns remove_columns add_timestamps remove_timestamps create_join_table drop_join_table
        add_foreign_key remove_foreign_key
        add_reference remove_reference add_belongs_to remove_belongs_to
        add_check_constraint remove_check_constraint
      ].each do |meth|
        define_method(meth) do |*args, **kwargs, &block|
          @__rh_pool.with_active_db do
            kwargs.empty? ? super(*args, &block) : super(*args, **kwargs, &block)
          end
        end
      end
    end

    class SecondaryDbPool
      attr_reader :path, :timeout, :owner_class, :db_config

      def initialize(path, timeout: 5000, owner_class: nil, db_config: nil)
        @path = path.to_s
        @timeout = (timeout || 5000).to_i
        @owner_class = owner_class
        @db_config = db_config || ActiveRecord::DatabaseConfigurations::HashConfig.new("test", "secondary", @path, "sqlite3")
        @mutex = Mutex.new
        @write_mutex = Mutex.new
        @write_owner = nil
        @write_cv = ConditionVariable.new
        @handles_by_thread = {}.compare_by_identity
        @all_handles = []
        @closed = false
        @connection = SecondaryConnection.new(self)
        ActiveRecord._install_secondary_pool_wrappers!
      end

      def closed?
        @closed
      end

      def connection
        @connection
      end

      def with_connection
        yield @connection
      end

      def release_connection
        if defined?(Db)
          if Db.respond_to?(:empty_query_cache)
            Db.empty_query_cache
          elsif Db.respond_to?(:query_cache_enabled?) && Db.query_cache_enabled?
            Db.query_cache_end
            Db.query_cache_begin
          end
        end
        nil
      end

      def schema_migration
        @schema_migration ||= ActiveRecord::SchemaMigration.new(self)
      end

      def migration_context
        ActiveRecord::MigrationContext.new(nil, schema_migration)
      end

      def with_active_db
        prev = Fiber[:rh_active_db_pool]
        Db.active_db_pool = self if defined?(Db) && Db.respond_to?(:active_db_pool=)
        yield
      ensure
        Fiber[:rh_active_db_pool] = prev
      end

      def thread_handle
        thr = Thread.current
        @mutex.synchronize do
          raise ActiveRecord::StatementInvalid, "Secondary database pool is disconnected" if @closed
          dbh = @handles_by_thread[thr]
          if dbh.nil? || dbh.closed?
            flags = SQLite3::Constants::Open::READWRITE | SQLite3::Constants::Open::CREATE
            flags |= SQLite3::Constants::Open::URI if @path.start_with?("file:")
            dbh = SQLite3::Database.new(@path, flags: flags)
            dbh.results_as_hash = false
            dbh.execute("PRAGMA journal_mode=WAL")
            dbh.execute("PRAGMA synchronous=NORMAL")
            dbh.execute("PRAGMA foreign_keys=ON")
            dbh.busy_handler_timeout = @timeout
            @handles_by_thread[thr] = dbh
            @all_handles << dbh
          end
          dbh
        end
      end

      def txn_depth
        map = (Thread.current[:rh_sec_txn_depth] ||= {})
        map[object_id] || 0
      end
      alias_method :_txn_depth, :txn_depth

      def txn_depth=(val)
        map = (Thread.current[:rh_sec_txn_depth] ||= {})
        map[object_id] = val
      end
      alias_method :_txn_depth=, :txn_depth=

      def _txn_joinable_bits
        map = (Thread.current[:rh_sec_txn_joinable_bits] ||= {})
        map[object_id] || 0
      end

      def _txn_joinable_bits=(val)
        map = (Thread.current[:rh_sec_txn_joinable_bits] ||= {})
        map[object_id] = val
      end

      def _txn_records
        map = (Thread.current[:rh_sec_txn_records] ||= {})
        map[object_id] ||= []
      end

      def _txn_callbacks
        map = (Thread.current[:rh_sec_txn_callbacks] ||= {})
        map[object_id] ||= []
      end

      def transaction_open?
        dbh = @mutex.synchronize { @handles_by_thread[Thread.current] }
        return false unless dbh && !dbh.closed?
        dbh.transaction_active?
      end

      def with_write_permit
        fiber = Fiber.current
        already = false
        timeout_ms = @timeout.nil? ? 5000 : @timeout.to_i
        deadline = timeout_ms > 0 ? (Process.clock_gettime(Process::CLOCK_MONOTONIC) + timeout_ms / 1000.0) : nil
        @write_mutex.synchronize do
          if @write_owner.equal?(fiber)
            already = true
          else
            until @write_owner.nil? || !@write_owner.alive?
              if deadline.nil?
                Db.raise_statement_error("database is locked", true)
              end
              rem = deadline - Process.clock_gettime(Process::CLOCK_MONOTONIC)
              if rem <= 0
                Db.raise_statement_error("database is locked", true)
              end
              @write_cv.wait(@write_mutex, rem)
            end
            @write_owner = fiber
          end
        end
        begin
          yield
        ensure
          unless already
            @write_mutex.synchronize do
              if @write_owner.equal?(fiber)
                @write_owner = nil
                @write_cv.signal
              end
            end
          end
        end
      end

      def exec(sql)
        Db.check_writable!(sql) if defined?(Db) && Db.respond_to?(:check_writable!)
        t0 = Db.sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC) : nil
        dbh = thread_handle
        rowid = nil
        changed = nil
        begin
          with_write_permit do
            begin
              dbh.execute(sql)
              rowid = dbh.last_insert_row_id
              changed = dbh.changes
            rescue SQLite3::Exception => e
              Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
            end
          end
        ensure
          spent = t0 ? Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0 : 0.0
          Fiber[:rh_exec_rowid] = [dbh, rowid, true] unless rowid.nil?
          Fiber[:rh_exec_changes] = [dbh, changed, true] unless changed.nil?
          Db.record_query_for_connection(sql, spent, @connection)
        end
        nil
      end

      def exec_returning(sql)
        Db.check_writable!(sql) if defined?(Db) && Db.respond_to?(:check_writable!)
        t0 = Db.sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC) : nil
        dbh = thread_handle
        rows = nil
        names = nil
        types = nil
        rowid = nil
        changed = nil
        begin
          with_write_permit do
            stmt = dbh.prepare(sql)
            begin
              names = stmt.columns
              types = stmt.respond_to?(:types) ? stmt.types : nil
              rows = stmt.execute.to_a
              rowid = dbh.last_insert_row_id
              changed = dbh.changes
            rescue SQLite3::Exception => e
              Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
            ensure
              stmt.close
            end
          end
        ensure
          spent = t0 ? Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0 : 0.0
          Fiber[:rh_exec_rowid] = [dbh, rowid, true] unless rowid.nil?
          Fiber[:rh_exec_changes] = [dbh, changed, true] unless changed.nil?
          Db.record_query_for_connection(sql, spent, @connection)
        end
        hit = { rows: rows, names: names, types: types, eof: true, sql: sql, bytes: 0 }
        Db::StmtHandle.new(nil, false, nil, sql, hit, 0)
      end

      def prepare(sql)
        Db.check_writable!(sql) if defined?(Db) && Db.respond_to?(:check_writable!)
        t0 = Db.sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) : nil
        dbh = thread_handle
        open = (dbh.instance_variable_get(:@rh_open) || Db.open_statements(dbh))
        begin
          stmt = dbh.prepare(sql)
        rescue SQLite3::Exception => e
          if t0
            spent = (Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0) / 1_000_000_000.0
            Db.record_query_for_connection(sql, spent, @connection)
          end
          Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
        end
        handle = Db.statement_handle(open, stmt, sql, false, false)
        handle.sec_connection = @connection
        handle.exec_dbh = dbh
        handle.sql_spent = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0 if t0
        handle
      end

      def transaction(requires_new: nil, joinable: true)
        with_active_db do
          depth = txn_depth
          wants_new = requires_new ? true : false
          if depth == 0 && transaction_open? && !wants_new
            # A transaction opened below ActiveRecord (e.g. raw_connection.transaction
            # or a manual BEGIN) already owns the handle; run unwrapped unless
            # `requires_new: true` asked for a savepoint.
            begin
              yield
            rescue ActiveRecord::Rollback
              nil
            end
          elsif depth == 0 && !transaction_open?
            commit_callbacks = false
            result = nil
            begin
              with_write_permit do
                exec("BEGIN IMMEDIATE")
                self.txn_depth = 1
                ActiveRecord::Base._txn_note_joinable(1, joinable)
                rolled_back = false
                body_errored = false
                begin
                  begin
                    begin
                      result = yield
                    rescue Exception
                      body_errored = true
                      raise
                    end
                  ensure
                    if !body_errored && !Db.thread_aborting?
                      ActiveRecord::Base._flush_deferred_touches_from(0)
                    end
                  end
                rescue ActiveRecord::Rollback
                  rolled_back = true
                  exec("ROLLBACK")
                  self.txn_depth = 0
                  begin
                    ActiveRecord::Base._rollback_enlisted(0)
                    ActiveRecord::Base._run_after_rollbacks_from(0)
                  ensure
                    ActiveRecord::Base._drop_after_commits_from(0)
                  end
                  return nil
                rescue Exception
                  rolled_back = true
                  begin
                    exec("ROLLBACK")
                  rescue StandardError
                    nil
                  end
                  self.txn_depth = 0
                  begin
                    ActiveRecord::Base._rollback_enlisted(0)
                    ActiveRecord::Base._run_after_rollbacks_from(0)
                  ensure
                    ActiveRecord::Base._drop_after_commits_from(0)
                  end
                  raise
                ensure
                  unless rolled_back
                    if Db.thread_aborting?
                      begin
                        exec("ROLLBACK")
                      rescue StandardError
                        nil
                      end
                      self.txn_depth = 0
                      begin
                        ActiveRecord::Base._rollback_enlisted(0)
                        ActiveRecord::Base._run_after_rollbacks_from(0)
                      ensure
                        ActiveRecord::Base._drop_after_commits_from(0)
                      end
                    else
                      begin
                        exec("COMMIT")
                        self.txn_depth = 0
                        commit_callbacks = true
                      rescue Exception
                        begin
                          exec("ROLLBACK")
                        rescue StandardError
                          nil
                        end
                        self.txn_depth = 0
                        begin
                          ActiveRecord::Base._rollback_enlisted(0)
                          ActiveRecord::Base._run_after_rollbacks_from(0)
                        ensure
                          ActiveRecord::Base._drop_after_commits_from(0)
                        end
                        raise
                      end
                    end
                  end
                end
              end
            ensure
              if commit_callbacks
                ActiveRecord::Base._commit_enlisted
                ActiveRecord::Base._run_after_commits_from(0)
              end
            end
            result
          else
            parent_joinable = ActiveRecord::Base._txn_parent_joinable?(depth)
            open_savepoint = wants_new || !parent_joinable
            sp = open_savepoint ? "rh_sec_sp_#{depth}_#{SecureRandom.hex(3)}" : nil
            run_callbacks = open_savepoint && !parent_joinable
            exec("SAVEPOINT #{sp}") if sp
            mark = _txn_records.length
            after_mark = _txn_callbacks.length
            new_depth = depth + 1
            self.txn_depth = new_depth
            ActiveRecord::Base._txn_note_joinable(new_depth, open_savepoint ? joinable : parent_joinable)
            rolled_back = false
            body_errored = false
            result = nil
            begin
              begin
                begin
                  result = yield
                rescue Exception
                  body_errored = true
                  raise
                end
              ensure
                if run_callbacks && !body_errored && !Db.thread_aborting?
                  ActiveRecord::Base._flush_deferred_touches_from(mark)
                end
              end
            rescue ActiveRecord::Rollback
              rolled_back = true
              self.txn_depth = depth
              if sp
                exec("ROLLBACK TO SAVEPOINT #{sp}")
                exec("RELEASE SAVEPOINT #{sp}")
                begin
                  ActiveRecord::Base._rollback_enlisted(mark)
                  ActiveRecord::Base._run_after_rollbacks_from(after_mark)
                ensure
                  ActiveRecord::Base._drop_after_commits_from(after_mark)
                end
              end
              return nil
            rescue Exception
              rolled_back = true
              self.txn_depth = depth
              if sp
                begin
                  exec("ROLLBACK TO SAVEPOINT #{sp}")
                  exec("RELEASE SAVEPOINT #{sp}")
                rescue StandardError
                  nil
                end
                begin
                  ActiveRecord::Base._rollback_enlisted(mark)
                  ActiveRecord::Base._run_after_rollbacks_from(after_mark)
                ensure
                  ActiveRecord::Base._drop_after_commits_from(after_mark)
                end
              end
              raise
            ensure
              unless rolled_back
                if Db.thread_aborting?
                  self.txn_depth = depth
                  if sp
                    begin
                      exec("ROLLBACK TO SAVEPOINT #{sp}")
                      exec("RELEASE SAVEPOINT #{sp}")
                    rescue StandardError
                      nil
                    end
                    begin
                      ActiveRecord::Base._rollback_enlisted(mark)
                      ActiveRecord::Base._run_after_rollbacks_from(after_mark)
                    ensure
                      ActiveRecord::Base._drop_after_commits_from(after_mark)
                    end
                  end
                else
                  begin
                    exec("RELEASE SAVEPOINT #{sp}") if sp
                  rescue Exception
                    self.txn_depth = depth
                    if sp
                      begin
                        exec("ROLLBACK TO SAVEPOINT #{sp}")
                        exec("RELEASE SAVEPOINT #{sp}")
                      rescue StandardError
                        nil
                      end
                      begin
                        ActiveRecord::Base._rollback_enlisted(mark)
                        ActiveRecord::Base._run_after_rollbacks_from(after_mark)
                      ensure
                        ActiveRecord::Base._drop_after_commits_from(after_mark)
                      end
                    end
                    raise
                  end
                  self.txn_depth = depth
                  if run_callbacks
                    ActiveRecord::Base._commit_enlisted_from(mark)
                    ActiveRecord::Base._run_after_commits_from(after_mark)
                  end
                end
              end
            end
            result
          end
        end
      end

      def disconnect!
        @mutex.synchronize do
          @closed = true
          @all_handles.each do |dbh|
            begin
              Db.release_open_statements(dbh) if defined?(Db) && Db.respond_to?(:release_open_statements)
            rescue StandardError
              nil
            end
            begin
              dbh.close unless dbh.closed?
            rescue StandardError
              nil
            end
          end
          @all_handles.clear
          @handles_by_thread.clear
        end
        nil
      end
    end
  end

  @_rh_secondary_pool_wrappers_installed = false
  @_rh_secondary_pool_wrappers_mutex = Mutex.new

  def self._secondary_pool_wrappers_installed?
    @_rh_secondary_pool_wrappers_installed
  end

  def self._install_secondary_pool_wrappers!
    return false if @_rh_secondary_pool_wrappers_installed
    @_rh_secondary_pool_wrappers_mutex.synchronize do
      return false if @_rh_secondary_pool_wrappers_installed
      SecondaryPoolQueryClassMethods._install_methods!
      SecondaryPoolInstanceMethods._install_methods!
      SecondaryPoolRelationMethods._install_methods!
      PrimaryConnectionPinMethods._install_methods!
      Base.singleton_class.prepend(SecondaryPoolQueryClassMethods)
      Base.prepend(SecondaryPoolInstanceMethods)
      Relation.prepend(SecondaryPoolRelationMethods) if defined?(ActiveRecord::Relation)
      Connection.prepend(PrimaryConnectionPinMethods) if defined?(ActiveRecord::Connection)
      @_rh_secondary_pool_wrappers_installed = true
    end
    true
  end

  module SecondaryPoolClassMethods
    def _rh_secondary_pool_for_class
      klass = self
      while klass && klass != ActiveRecord::Base && klass.is_a?(Class)
        pool = klass.instance_variable_get(:@_rh_secondary_pool)
        return pool if pool && !pool.closed?
        klass = klass.superclass
      end
      nil
    end

    def _rh_active_secondary_pool
      pool = _rh_secondary_pool_for_class
      return pool if pool
      explicit = (defined?(Db) && Db.respond_to?(:active_db_pool)) ? Db.active_db_pool : nil
      return explicit if explicit.is_a?(ActiveRecord::ConnectionAdapters::SecondaryDbPool) && explicit.owner_class.nil? && !explicit.closed?
      nil
    end

    def lease_connection
      connection
    end

    def _rh_primary_raw_requires_new
      depths = (Fiber[:rh_raw_txn_depths] ||= {})
      raw_depth = depths[:ar_primary].to_i
      savepoint = "rh_raw_ar_sp_#{raw_depth}"
      Db.exec("SAVEPOINT #{savepoint}")
      depths[:ar_primary] = raw_depth + 1
      settled = false
      begin
        result = yield
        Db.exec("RELEASE SAVEPOINT #{savepoint}")
        settled = true
        result
      rescue ActiveRecord::Rollback
        ActiveRecord::RawConnection._rollback_savepoint(savepoint)
        settled = true
        nil
      rescue Exception
        ActiveRecord::RawConnection._rollback_savepoint(savepoint)
        settled = true
        raise
      ensure
        if raw_depth == 0
          depths.delete(:ar_primary)
        else
          depths[:ar_primary] = raw_depth
        end
        unless settled
          if Db.thread_aborting?
            ActiveRecord::RawConnection._rollback_savepoint(savepoint)
          else
            Db.exec("RELEASE SAVEPOINT #{savepoint}")
          end
        end
      end
    end

    def _rh_primary_raw_requires_new?(requires_new)
      requires_new &&
        defined?(Db) &&
        Db.respond_to?(:_txn_depth) &&
        Db._txn_depth == 0 &&
        Db.transaction_open? &&
        !(self == ActiveRecord::Base && Db.respond_to?(:connection_slot) && Db.connection_slot(true) != Db.connection_slot(false))
    end

    def transaction(isolation: nil, requires_new: nil, joinable: true, &block)
      if ActiveRecord._secondary_pool_wrappers_installed?
        pool = _rh_active_secondary_pool
        if pool
          return pool.transaction(requires_new: requires_new, joinable: joinable, &block)
        end
        if defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?
          return Db.with_primary_db do
            if _rh_primary_raw_requires_new?(requires_new)
              _rh_primary_raw_requires_new(&block)
            else
              super(isolation: isolation, requires_new: requires_new, joinable: joinable, &block)
            end
          end
        end
      end
      if _rh_primary_raw_requires_new?(requires_new)
        return _rh_primary_raw_requires_new(&block)
      end
      super
    end

    def _rh_with_model_db
      return yield unless defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?
      pool = _rh_secondary_pool_for_class
      if pool
        pool.with_active_db { yield }
      else
        explicit = Db.active_db_pool
        if explicit.is_a?(ActiveRecord::ConnectionAdapters::SecondaryDbPool) && explicit.owner_class.nil? && !explicit.closed?
          yield
        else
          Db.with_primary_db { yield }
        end
      end
    end

    def self._wrap_adapter_methods_for(klass)
      return if klass.nil? || !klass.is_a?(Class) || klass == ActiveRecord::Base
      return if klass.instance_variable_get(:@_rh_adapter_db_wrapped)
      klass.instance_variable_set(:@_rh_adapter_db_wrapped, true)
      class_adapters = %i[_adapter_find_by_id _adapter_all _adapter_last _adapter_count _adapter_truncate].select do |m|
        klass.singleton_class.method_defined?(m, false)
      end
      unless class_adapters.empty?
        mod = Module.new
        class_adapters.each do |m|
          mod.define_method(m) do |*args, &block|
            _rh_with_model_db { super(*args, &block) }
          end
          mod.send(:ruby2_keywords, m)
        end
        klass.singleton_class.prepend(mod)
      end
      inst_adapters = %i[_adapter_insert _adapter_update _adapter_touch _adapter_delete _adapter_reload].select do |m|
        klass.method_defined?(m, false)
      end
      unless inst_adapters.empty?
        imod = Module.new
        inst_adapters.each do |m|
          imod.define_method(m) do |*args, &block|
            self.class._rh_with_model_db { super(*args, &block) }
          end
          imod.send(:ruby2_keywords, m)
        end
        klass.prepend(imod)
      end
    end

    def establish_connection(config = nil)
      db_path = if config.is_a?(ActiveRecord::DatabaseConfigurations::HashConfig)
        config.database
      elsif config.is_a?(Hash)
        (config[:database] || config["database"]).to_s
      else
        config.to_s
      end
      if self == ActiveRecord::Base
        Db.close if Db.respond_to?(:close)
        Db.configure(db_path)
        ActiveRecord::ConnectionAdapters::DB_POOL._reset_schema_migration! if ActiveRecord::ConnectionAdapters::DB_POOL.respond_to?(:_reset_schema_migration!)
        if config.is_a?(ActiveRecord::DatabaseConfigurations::HashConfig)
          ActiveRecord::Tasks::DatabaseTasks.current_db_config = config if ActiveRecord::Tasks::DatabaseTasks.respond_to?(:current_db_config=)
        else
          env = (defined?(Rails) && Rails.respond_to?(:env_name) && !Rails.env_name.to_s.empty?) ? Rails.env_name.to_s : "test"
          hc = ActiveRecord::DatabaseConfigurations::HashConfig.new(env, "primary", db_path, "sqlite3")
          ActiveRecord::Tasks::DatabaseTasks.current_db_config = hc if ActiveRecord::Tasks::DatabaseTasks.respond_to?(:current_db_config=)
        end
        return ActiveRecord::ConnectionAdapters::DB_POOL
      end

      remove_connection(self)
      if defined?(Db) && Db.respond_to?(:register_primary_table)
        begin
          Db.with_primary_db do
            ActiveRecord::Base.connection.select_rows(
              "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%'"
            ).each { |row| Db.register_primary_table(row[0].to_s) if row && row[0] }
          end
        rescue StandardError
          nil
        end
      end
      timeout = config.is_a?(Hash) ? (config[:timeout] || config["timeout"] || 5000).to_i : 5000
      env = (defined?(Rails) && Rails.respond_to?(:env_name) && !Rails.env_name.to_s.empty?) ? Rails.env_name.to_s : "test"
      hc = config.is_a?(ActiveRecord::DatabaseConfigurations::HashConfig) ? config : ActiveRecord::DatabaseConfigurations::HashConfig.new(env, name.to_s, db_path, "sqlite3")
      pool = ActiveRecord::ConnectionAdapters::SecondaryDbPool.new(db_path, timeout: timeout, owner_class: self, db_config: hc)
      tables = []
      ([self] + (respond_to?(:descendants) ? descendants : [])).each do |sub|
        next unless sub.respond_to?(:table_name)
        begin
          t = sub.table_name
          tables << t.to_s if t && !t.to_s.empty?
        rescue StandardError, NotImplementedError
          nil
        end
      end
      Db.register_secondary_pool(pool, tables) if defined?(Db) && Db.respond_to?(:register_secondary_pool)
      @_rh_secondary_pool = pool
      if ActiveRecord::Base.respond_to?(:descendants)
        ActiveRecord::Base.descendants.each { |klass| SecondaryPoolClassMethods._wrap_adapter_methods_for(klass) }
      end
      pool
    end

    def remove_connection(klass = self)
      pool = klass.instance_variable_get(:@_rh_secondary_pool)
      if pool
        pool.disconnect!
        Db.unregister_secondary_pool(pool) if defined?(Db) && Db.respond_to?(:unregister_secondary_pool)
        klass.instance_variable_set(:@_rh_secondary_pool, nil)
      end
      nil
    end
  end

  module SecondaryPoolQueryClassMethods
    def connection_pool
      pool = _rh_active_secondary_pool
      return pool if pool
      super
    end

    def connection
      pool = _rh_active_secondary_pool
      return pool.connection if pool
      super
    end

    def self._install_methods!
      %i[
        find find_by find_by! create create! create_or_find_by create_or_find_by!
        insert insert! insert_all insert_all! upsert upsert_all
        delete delete_all destroy destroy_all update update_all
        count exists? first first! last last! take take! pluck pick ids
        minimum maximum sum average
        column_names columns columns_hash table_exists?
      ].each do |meth|
        next unless ActiveRecord::Base.singleton_class.method_defined?(meth)
        define_method(meth) do |*args, &block|
          _rh_with_model_db { super(*args, &block) }
        end
        ruby2_keywords(meth)
      end
    end
  end

  module SecondaryPoolInstanceMethods
    def self._install_methods!
      %i[
        save save! update update! destroy destroy! delete reload touch
        update_column update_columns increment! decrement! toggle! lock! with_lock
      ].each do |meth|
        next unless ActiveRecord::Base.method_defined?(meth)
        define_method(meth) do |*args, &block|
          return super(*args, &block) unless defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?
          pool = self.class._rh_secondary_pool_for_class
          if pool
            pool.with_active_db { super(*args, &block) }
          else
            explicit = Db.active_db_pool
            if explicit.is_a?(ActiveRecord::ConnectionAdapters::SecondaryDbPool) && explicit.owner_class.nil? && !explicit.closed?
              super(*args, &block)
            else
              Db.with_primary_db { super(*args, &block) }
            end
          end
        end
        ruby2_keywords(meth)
      end
    end
  end

  module SecondaryPoolRelationMethods
    def self._install_methods!
      %i[
        to_a load load_records each pluck pick ids count size empty? any? many? one? none? exists?
        first first! last last! take take! find find_by find_by! sole find_sole_by
        minimum maximum sum average calculate
        delete_all update_all destroy_all create create! first_or_create first_or_create!
        insert_all insert_all! upsert_all
      ].each do |meth|
        next unless defined?(ActiveRecord::Relation) && ActiveRecord::Relation.method_defined?(meth)
        define_method(meth) do |*args, &block|
          return super(*args, &block) unless defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?
          model = @model
          pool = (model && model.respond_to?(:_rh_secondary_pool_for_class)) ? model._rh_secondary_pool_for_class : nil
          if pool
            pool.with_active_db { super(*args, &block) }
          else
            explicit = Db.active_db_pool
            if explicit.is_a?(ActiveRecord::ConnectionAdapters::SecondaryDbPool) && explicit.owner_class.nil? && !explicit.closed?
              super(*args, &block)
            else
              Db.with_primary_db { super(*args, &block) }
            end
          end
        end
        ruby2_keywords(meth)
      end
    end
  end

  module PrimaryConnectionPinMethods
    def self._install_methods!
      %i[
        create_table
        execute exec_query exec_update exec_delete exec_insert
        select_rows select_all select_value select_values select_one
        data_source_exists? table_exists? columns column_names columns_hash
        indexes foreign_keys check_constraints
        drop_table rename_table change_table
        add_column remove_column rename_column change_column change_column_null change_column_default
        add_index remove_index rename_index index_exists?
        add_columns remove_columns add_timestamps remove_timestamps create_join_table drop_join_table
        add_foreign_key remove_foreign_key
        add_reference remove_reference add_belongs_to remove_belongs_to
        add_check_constraint remove_check_constraint
      ].each do |meth|
        next unless defined?(ActiveRecord::Connection) && ActiveRecord::Connection.method_defined?(meth)
        define_method(meth) do |*args, &block|
          if !is_a?(ActiveRecord::ConnectionAdapters::SecondaryConnection) && defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?
            Db.with_primary_db { super(*args, &block) }
          else
            super(*args, &block)
          end
        end
        ruby2_keywords(meth)
      end
    end
  end

  Base.singleton_class.prepend(SecondaryPoolClassMethods)
  _install_secondary_pool_wrappers! if defined?(Db) && Db.respond_to?(:has_secondary_pools?) && Db.has_secondary_pools?
end

if defined?(SolidQueue)
  module SolidQueue
    def self.holds_the_queue
      (defined?(ActiveJob::Base) && ActiveJob::Base.respond_to?(:queue_adapter_name) && ActiveJob::Base.queue_adapter_name == "solid_queue") ||
        Rails.application.active_job_queue_adapter == "solid_queue"
    end
  end
end

if defined?(ActiveJob::QueueAdapters::SolidQueueAdapter)
  module ActiveJob
    module QueueAdapters
      class SolidQueueAdapter
        def queue_adapter_name
          "solid_queue"
        end
      end
    end
  end
end
