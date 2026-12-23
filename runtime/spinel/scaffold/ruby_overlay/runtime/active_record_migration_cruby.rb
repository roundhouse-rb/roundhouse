# frozen_string_literal: true
# CRuby-only runtime support for Rails migrations (`ActiveRecord::Migration[version]`),
# SQLite DDL helpers on `ActiveRecord::Connection`, `ActiveRecord::Base#values_at`,
# and ad-hoc migration model subclasses (`class MigrationX < ActiveRecord::Base;
# self.table_name = "xs"; end`) backed dynamically by `PRAGMA table_info`.
module ActiveRecord
  class IrreversibleMigration < StandardError; end unless const_defined?(:IrreversibleMigration)

  class Connection
    NO_DEFAULT = Object.new.freeze

    def self.quote_identifier(name)
      "\"#{name.to_s.gsub('"', '""')}\""
    end

    def self.sqlite_type_sql(type)
      case type.to_sym
      when :string then "varchar"
      when :text then "text"
      when :integer then "integer"
      when :bigint then "bigint"
      when :float then "float"
      when :decimal then "decimal"
      when :boolean then "boolean"
      when :datetime, :timestamp then "datetime"
      when :date then "date"
      when :time then "time"
      when :json, :jsonb then "json"
      when :binary then "blob"
      else type.to_s
      end
    end

    def table_exists?(name)
      data_source_exists?(name)
    end

    def column_names(table)
      select_rows("PRAGMA table_info(#{quote(table.to_s)})").map { |row| row[1].to_s }
    end

    def columns(table)
      select_rows("PRAGMA table_info(#{quote(table.to_s)})").map do |row|
        ActiveRecord::Column.new(row[1].to_s, row[2].to_s, row[3].to_i == 0)
      end
    end

    def add_column(table, column, type, default: NO_DEFAULT, null: true, limit: nil, precision: nil, scale: nil, **_options)
      sql = +"ALTER TABLE #{Connection.quote_identifier(table)} ADD COLUMN #{Connection.quote_identifier(column)} #{Connection.sqlite_type_sql(type)}"
      unless default.equal?(NO_DEFAULT)
        sql << " DEFAULT " << quote_default_for_ddl(default, type)
      end
      sql << " NOT NULL" if null == false
      execute_ddl_in_slot(sql)
    end

    def remove_column(table, column, _type = nil, **_options)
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
      execute_ddl_in_slot("ALTER TABLE #{Connection.quote_identifier(table)} DROP COLUMN #{Connection.quote_identifier(column)}")
    end

    def rename_column(table, old_name, new_name)
      execute_ddl_in_slot("ALTER TABLE #{Connection.quote_identifier(table)} RENAME COLUMN #{Connection.quote_identifier(old_name)} TO #{Connection.quote_identifier(new_name)}")
    end

    def add_index(table, columns, name: nil, unique: false, where: nil, if_not_exists: false, **_options)
      cols = Array(columns).map(&:to_s)
      idx_name = (name || "index_#{table}_on_#{cols.join("_and_")}").to_s
      sql = +"CREATE "
      sql << "UNIQUE " if unique
      sql << "INDEX "
      sql << "IF NOT EXISTS " if if_not_exists
      sql << "#{Connection.quote_identifier(idx_name)} ON #{Connection.quote_identifier(table)} ("
      sql << cols.map { |c| Connection.quote_identifier(c) }.join(", ")
      sql << ")"
      sql << " WHERE #{where}" if where
      execute_ddl_in_slot(sql)
    end

    def remove_index(table, column = nil, name: nil, if_exists: false, **_options)
      idx_name = if name
        name.to_s
      elsif column
        cols = Array(column).map(&:to_s)
        "index_#{table}_on_#{cols.join("_and_")}"
      else
        raise ArgumentError, "remove_index requires column or name"
      end
      sql = +"DROP INDEX "
      sql << "IF EXISTS " if if_exists
      sql << Connection.quote_identifier(idx_name)
      execute_ddl_in_slot(sql)
    end

    def create_table(table, id: true, force: false, if_not_exists: false, **_options)
      drop_table(table, if_exists: true) if force
      t = TableDefinition.new(self, table.to_s, id: id)
      yield t if block_given?
      sql = +"CREATE TABLE "
      sql << "IF NOT EXISTS " if if_not_exists
      sql << "#{Connection.quote_identifier(table)} (#{t.column_sqls.join(", ")})"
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

    private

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
      quote(default)
    end

    class TableDefinition
      attr_reader :column_sqls, :indexes

      def initialize(connection, table_name, id: true)
        @connection = connection
        @table_name = table_name
        @column_sqls = []
        @indexes = []
        @column_sqls << "\"id\" integer PRIMARY KEY AUTOINCREMENT NOT NULL" if id
      end

      %i[string text integer bigint float decimal boolean datetime timestamp date time json jsonb binary].each do |kind|
        define_method(kind) do |name, default: Connection::NO_DEFAULT, null: true, **_opts|
          col = +"#{Connection.quote_identifier(name)} #{Connection.sqlite_type_sql(kind)}"
          unless default.equal?(Connection::NO_DEFAULT)
            col << " DEFAULT " << @connection.send(:quote_default_for_ddl, default, kind)
          end
          col << " NOT NULL" if null == false
          @column_sqls << col
        end
      end

      def timestamps(null: false, **_opts)
        datetime(:created_at, null: null)
        datetime(:updated_at, null: null)
      end

      def references(name, null: true, index: true, polymorphic: false, **_opts)
        fk = :"#{name}_id"
        integer(fk, null: null)
        if polymorphic
          string(:"#{name}_type", null: null)
          @indexes << [[:"#{name}_type", fk], {}] if index
        elsif index
          @indexes << [[fk], index.is_a?(Hash) ? index : {}]
        end
      end
      alias_method :belongs_to, :references

      def index(columns, **opts)
        @indexes << [columns, opts]
      end
    end
  end

  class Migration
    class << self
      attr_accessor :verbose

      def [](_version)
        self
      end

      def disable_ddl_transaction!
        @disable_ddl_transaction = true
      end

      def disable_ddl_transaction
        !!@disable_ddl_transaction
      end
    end
    self.verbose = true

    def connection
      ActiveRecord::Base.connection
    end

    def migrate(direction)
      case direction.to_sym
      when :up
        respond_to?(:up) ? up : change
      when :down
        if respond_to?(:down)
          down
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

    def method_missing(name, *args, **kwargs, &block)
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
        rows = conn.select_rows("PRAGMA table_info(#{conn.quote(table_name)})")
        meta = rows.map do |row|
          col_name = row[1].to_s
          sql_type = row[2].to_s
          col_type = ActiveRecord::Column.new(col_name, sql_type, row[3].to_i == 0).type
          {
            name: col_name,
            sym: col_name.to_sym,
            sql_type: sql_type,
            type: col_type,
            default_raw: row[4],
            pk: row[5].to_i > 0,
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
            mod.define_method(:"#{cname}=") { |v| @__dyn_attrs[cname] = v }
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
        __dyn_columns_meta.map { |c| ActiveRecord::Column.new(c[:name], c[:sql_type], true) }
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
        else
          value
        end
      end

      def __encode_dyn_value(meta, value)
        return nil if value.nil?
        return RoundhouseJsonColumn.dump(value) if value.is_a?(Hash) || value.is_a?(Array)
        case meta[:type]
        when :boolean
          (value == false || value == 0 || value == "0" || value == "f" || value == "false") ? 0 : 1
        when :json, :jsonb
          value.is_a?(String) ? value : RoundhouseJsonColumn.dump(value)
        when :datetime, :time
          value.is_a?(Time) ? ActiveSupport.format_db_time(value) : value
        else
          value
        end
      end

      def __parse_sqlite_default(meta)
        raw = meta[:default_raw]
        return nil if raw.nil?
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
    end

    module InstanceMethods
      def initialize(attrs = {})
        super()
        @__dyn_attrs = {}
        self.class.__dyn_columns_meta.each do |meta|
          @__dyn_attrs[meta[:name]] = self.class.__parse_sqlite_default(meta)
        end
        if attrs.is_a?(Hash)
          attrs.each { |k, v| @__dyn_attrs[k.to_s] = v }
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
        @__dyn_attrs[key.to_s] = value
      end

      def has_attribute?(name)
        @__dyn_attrs.key?(name.to_s)
      end

      def attributes
        @__dyn_attrs.dup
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
      @__dynamic_table_name
    end

    # Rails' `ActiveRecord::AttributeMethods#values_at`: evaluates each
    # named attribute/method and returns their values in order.
    def values_at(*methods)
      methods.flatten.map { |method| public_send(method) }
    end
  end
end
