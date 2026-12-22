# frozen_string_literal: true
# CRuby-only ActiveRecord::Base extensions: `find_by!`, record equality, `sanitize_sql` in pieces,
# error lists made on first read.
#
# Lives on the CRuby overlay, not shared runtime/ruby/active_record/base.rb:
# the shared Base transpiles method-by-method into every target's model
# modules, and the strict targets don't carry a generic `find_by/1` for it
# to call (elixir CI: `undefined function find_by/1` in every model).
# Class-method inheritance makes this reach every model on CRuby. When
# lobsters comes up on another target, that target grows its own variant.
module ActiveRecord
  class Base
    def self.find_by!(conditions)
      result = find_by(conditions)
      raise RecordNotFound.new("Couldn't find #{name}", name, primary_key) if result.nil?
      result
    end

    # Rails' `sanitize_sql([sql, *binds])` for a statement in ASCII. The shared body
    # (connection.rb), written in the shape every target lowers, adds two new Strings per
    # character: Campfire's 230-character search statement cost 460 objects. Here the marks are
    # found with `index` and the text between two placeholders is copied in one piece. The same
    # rules: a `?` outside a quoted literal takes the next bind or, with none left, is dropped; a
    # quote runs to the same quote, or to the end. The answer is the shared body's String: a new
    # UTF-8 one, or its frozen "" when nothing was written. A statement with a character outside
    # ASCII takes the shared body.
    class << self
      alias_method :_shared_sanitize_sql, :sanitize_sql
    end

    def self.sanitize_sql(statement)
      sql = statement[0].to_s
      return _shared_sanitize_sql(statement) unless sql.ascii_only?
      out = +""
      bind = 1
      copied = 0
      n = sql.bytesize
      q = sql.index("?")
      s = sql.index("'")
      d = sql.index("\"")
      while q
        open = s && s < q ? s : nil
        open = d if d && d < q && (open.nil? || d < open)
        if open
          close = sql.index(open == s ? "'" : "\"", open + 1)
          break if close.nil?
          from = close + 1
          s = sql.index("'", from) if s && s < from
          d = sql.index("\"", from) if d && d < from
          q = sql.index("?", from) if q < from
          next
        end
        out << sql.byteslice(copied, q - copied) if q > copied
        if bind < statement.length
          out << ActiveRecord.adapter.escape_value(statement[bind])
          bind += 1
        end
        copied = q + 1
        q = sql.index("?", copied)
      end
      out << sql.byteslice(copied, n - copied) if copied < n
      out.empty? ? "" : out
    end

    # Rails record equality: same class + same persisted id (AR core's
    # `==`). Without it, `@showing_user != @user` compares OBJECT
    # IDENTITY — two hydrations of the same row are never equal, so
    # users/show rendered its own-profile "Send a Message" subnav for
    # everyone. `eql?`/`hash` follow AR core so Hash/Set membership
    # agrees with `==`.
    #
    # AR core guards on `!id.nil?`, but an unsaved record's `id` is 0 here
    # (roundhouse#1478), so that guard let any two new records of a class
    # be equal and hash alike: `[a, b].uniq` kept one. A record has a key
    # when it was saved (`persisted?`, or `destroyed?`: a destroyed record
    # keeps its id) or was given an id that isn't the unsaved one: 0, or
    # `""` for a string primary key such as a uuid. Both sides need one,
    # so `==` stays symmetric, as Rails' is for a new record built with an
    # id (`Article.new(id: 1) == Article.find(1)`).
    def ==(other)
      super ||
        (other.instance_of?(self.class) && _equality_key? && other._equality_key? && other.id == id)
    end
    alias eql? ==

    def hash
      _equality_key? ? [self.class, id].hash : super
    end

    # AR core's `<=>`: records of one class order by their keys
    # (`to_key`, nil for a record without one), so `[bob, dave].sort`
    # sorts by id; another class compares as Object's does.
    def <=>(other)
      return super unless other.is_a?(self.class)
      mine = _equality_key? ? [id] : nil
      theirs = other._equality_key? ? [other.id] : nil
      mine <=> theirs
    end

    def _equality_key?
      persisted? || destroyed? || !(id.nil? || id == 0 || id == "")
    end
  
    # Rails' `errors[attribute]` asked with a name the lowering does not see (`object.errors[attribute_name]` in a
    # gem's builder): the accumulator answers it from the details, an Integer index as the Array it is. So does
    # `messages`, read from code the compiler does not lower (a spec's `errors.messages.dig(:title)`).
    class ErrorMessages < Array
      def initialize(record, messages)
        super(messages)
        @record = record
      end

      def [](*args)
        key = args.first
        args.size == 1 && (key.is_a?(Symbol) || key.is_a?(String)) ? @record.error_messages_for(key.to_s) : super
      end

      def clear
        super
        @record.error_details.clear
        self
      end

      def messages
        ActiveSupport.errors_messages(@record.error_details)
      end

      def full_messages
        to_a
      end

      def objects
        @record.error_details
      end

      def where(attribute, type = nil, **_options)
        attr = attribute.to_s
        if type.nil?
          @record.error_details.select { |e| e.attribute == attr }
        elsif type.is_a?(Symbol)
          kind = type.to_s
          @record.error_details.select { |e| e.attribute == attr && e.symbolic && e.kind == kind }
        else
          kind = type.to_s
          @record.error_details.select { |e| e.attribute == attr && !e.symbolic && e.kind == kind }
        end
      end

      def of_kind?(attribute, type = :invalid)
        if type.is_a?(Symbol)
          where(attribute, type).any?
        else
          @record.error_messages_for(attribute.to_s).include?(type.to_s)
        end
      end

      def added?(attribute, type = :invalid, **options)
        if type.is_a?(Symbol)
          matches = where(attribute, type, **options)
          if options.empty?
            matches.any? { |e| !e.respond_to?(:optionless) || e.optionless }
          else
            matches.any?
          end
        else
          @record.error_messages_for(attribute.to_s).include?(type.to_s)
        end
      end

      def delete(attribute, type = nil)
        attr = attribute.to_s
        removed = []
        @record.error_details.reject! do |e|
          match = e.attribute == attr && (type.nil? || (e.symbolic == type.is_a?(Symbol) && e.kind == type.to_s))
          removed << e.message if match
          match
        end
        if !removed.empty?
          replace(@record.error_details.map(&:full_message))
          removed
        else
          nil
        end
      end

      def full_messages_for(attribute)
        @record.error_full_messages_for(attribute.to_s)
      end

      def messages_for(attribute)
        @record.error_messages_for(attribute.to_s)
      end

      def include?(attribute)
        if attribute.is_a?(Symbol) || attribute.is_a?(String)
          where(attribute).any? || super
        else
          super
        end
      end
      alias_method :key?, :include?

      def to_hash(full_messages = false)
        out = {}
        @record.error_details.each do |e|
          (out[e.attribute.to_sym] ||= []) << (full_messages ? e.full_message : e.message)
        end
        out
      end

      def details
        out = {}
        @record.error_details.each do |e|
          (out[e.attribute.to_sym] ||= []) << { error: _detail_type(e) }
        end
        out
      end

      def merge!(other)
        return self if equal?(other)
        if other.respond_to?(:objects)
          other.objects.dup.each do |e|
            optless = e.respond_to?(:optionless) ? e.optionless : true
            _append_error_detail(e.attribute, _detail_type(e), e.message, optless)
          end
        elsif other.respond_to?(:each)
          other.each { |m| add(:base, m.to_s) }
        end
        self
      end

      def import(error, override_options = {})
        attr = (override_options[:attribute] || error.attribute).to_s
        type = override_options.key?(:type) ? override_options[:type] : _detail_type(error)
        optless = error.respond_to?(:optionless) ? error.optionless : true
        _append_error_detail(attr, type, error.message, optless)
      end

      # Runtime fallback for `errors.add(attribute, type = :invalid, **options)`
      # when a dynamic attribute or unlowered keyword form (`errors.add(:url, :invalid, message: "...")`)
      # reaches CRuby without compile-time `lower::errors_add` expansion.
      DEFAULT_ERROR_MESSAGES = {
        invalid: "is invalid",
        blank: "can't be blank",
        empty: "can't be empty",
        taken: "has already been taken",
        present: "must be blank",
        accepted: "must be accepted",
        inclusion: "is not included in the list",
        exclusion: "is reserved",
        confirmation: "doesn't match"
      }.freeze

      def add(attribute, type = :invalid, **options)
        attr = attribute.to_s
        symbolic = type.is_a?(Symbol)
        kind = type.to_s
        msg = if !options[:message].nil?
          raw = options[:message]
          raw = raw.call if raw.respond_to?(:call)
          raw.is_a?(Symbol) ? _resolve_error_symbol(raw, options) : raw.to_s
        elsif symbolic
          _resolve_error_symbol(type, options)
        elsif type.respond_to?(:call)
          type.call.to_s
        else
          kind
        end
        optionless = options.all? { |k, _| k == :message || k == :strict }
        _append_error_detail(attr, type, msg, optionless)
      end

      private

      def _append_error_detail(attribute, type, msg, optionless)
        attr = attribute.to_s
        symbolic = type.is_a?(Symbol)
        kind = type.to_s
        full = if attr == "base"
          msg
        else
          human = @record.class.respond_to?(:human_attribute_name) ? @record.class.human_attribute_name(attr) : ActiveSupport.humanize(attr.tr(".", "_"))
          "#{human} #{msg}"
        end
        self << full
        detail = ActiveRecord::ErrorDetail.new(attr, kind, msg, full, symbolic, optionless)
        @record.error_details << detail
        detail
      end

      def _detail_type(detail)
        if detail.respond_to?(:type)
          detail.type
        elsif detail.respond_to?(:symbolic) && detail.symbolic
          detail.kind.to_sym
        else
          detail.kind
        end
      end

      def _resolve_error_symbol(sym, options)
        if defined?(::I18n) && ::I18n.respond_to?(:t)
          opts = options.reject { |k, _| k == :message || k == :strict }
          translated = begin
            ::I18n.t(:"errors.messages.#{sym}", **opts, default: :"__rh_missing__")
          rescue StandardError
            :"__rh_missing__"
          end
          return translated.to_s unless translated == :"__rh_missing__"
        end
        DEFAULT_ERROR_MESSAGES.fetch(sym) { sym.to_s.tr("_", " ") }
      end
    end

    # Rails' `ActiveRecord::AutosaveAssociation#destroyed_by_association`:
    # nil on direct destroys, or the parent association reflection during
    # dependent destruction. Avoids NameError in `before_destroy`/`after_destroy`
    # callbacks that guard on `unless destroyed_by_association`.
    attr_accessor :destroyed_by_association

    # Base's constructor without the two error lists: a record makes them when one is first read,
    # as Rails' `errors` does (`@errors ||= Errors.new(self)`). A page builds many records it never
    # validates, Campfire's room page about 130, and each made two empty Arrays. The shared body
    # (base.rb) keeps them for the strict targets, whose `@errors` holds no nil; it stays reachable
    # as `_shared_initialize`, so a test can hold the two to the same ivars.
    alias_method :_shared_initialize, :initialize

    def initialize(_attrs = {})
      @id_previously_changed = false
      @persisted = false
      @destroyed = false
    end

    NO_ATTRIBUTE_API_NAMES = [].freeze

    # The shared body (base.rb) builds this empty list at each ask, and a chain on an association asks
    # `has_attribute?` of each row it loads. A model with `attribute` names answers its own, frozen by
    # `emit::ruby::record_reads`.
    def self.schema_attribute_api_names
      NO_ATTRIBUTE_API_NAMES
    end

    NO_ERROR_MESSAGES = [].freeze

    def errors
      e = @errors
      return @errors = ErrorMessages.new(self, NO_ERROR_MESSAGES) if e.nil?
      @errors = ErrorMessages.new(self, e) if e.instance_of?(Array)
      @errors
    end

    def error_details
      @error_details ||= []
    end

    # The Dirty baseline every hydrated row takes (`_note_hydrated`), copied as a table: the shared body
    # (connection.rb) builds the copy key by key, hashing and storing each column of each row again, and a
    # page hydrates many rows (Campfire's room page about 130). That copy is always a plain Hash;
    # `transform_values` keeps an identity Hash's comparison and the indifferent Hash answers its own class,
    # so those two are copied the old way. The shared body stays reachable as `_shared_attributes_snapshot`.
    alias_method :_shared_attributes_snapshot, :_attributes_snapshot

    def _attributes_snapshot
      snap = attributes.transform_values { |value| value.is_a?(Array) ? value.dup : value }
      snap.instance_of?(Hash) && !snap.compare_by_identity? ? snap : {}.merge!(snap)
    end

    # Rails' `ActiveModel::AttributeMethods::BeforeTypeCast#read_attribute_before_type_cast`:
    # returns the raw stored ivar (`@<attr>_raw` for temporal columns, `@<attr>`
    # for serialized / rich-text columns like `ActionText::RichText#body`, or
    # `self[attr]` fallback) before type-casting wrappers like `ActionText::Content`.
    def read_attribute_before_type_cast(attr_name)
      key = attr_name.to_s
      raw_ivar = :"@#{key}_raw"
      return instance_variable_get(raw_ivar) if instance_variable_defined?(raw_ivar)
      ivar = :"@#{key}"
      return instance_variable_get(ivar) if instance_variable_defined?(ivar)
      self[key]
    end

    # Rails / turbo-rails `Turbo::Broadcastable` instance methods delegating to
    # `Turbo::StreamsChannel` (respecting `suppressing_turbo_broadcasts?`).
    def _turbo_broadcast_suppressed?
      self.class.respond_to?(:suppressing_turbo_broadcasts?) && self.class.suppressing_turbo_broadcasts?
    end
    private :_turbo_broadcast_suppressed?

    def broadcast_replace_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_replace_to(*streamables, **rendering)
    end

    def broadcast_replace_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_replace_later_to(*streamables, **rendering)
    end

    def broadcast_update_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_update_to(*streamables, **rendering)
    end

    def broadcast_update_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_update_later_to(*streamables, **rendering)
    end

    def broadcast_append_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_append_to(*streamables, **rendering)
    end

    def broadcast_append_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_append_later_to(*streamables, **rendering)
    end

    def broadcast_prepend_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_prepend_to(*streamables, **rendering)
    end

    def broadcast_prepend_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_prepend_later_to(*streamables, **rendering)
    end

    def broadcast_remove_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_remove_to(*streamables, **rendering)
    end

    def broadcast_before_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_before_to(*streamables, **rendering)
    end

    def broadcast_after_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_after_to(*streamables, **rendering)
    end

    def broadcast_action_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_action_to(*streamables, **rendering)
    end

    def broadcast_action_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_action_later_to(*streamables, **rendering)
    end

    def broadcast_render_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_render_to(*streamables, **rendering)
    end

    def broadcast_render_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_render_later_to(*streamables, **rendering)
    end

    def _default_broadcast_target_options(rendering)
      return rendering if rendering.key?(:target) || rendering.key?(:targets)
      target = defined?(::ActionView::ViewHelpers) ? ::ActionView::ViewHelpers.dom_id(self) : "#{self.class.name.downcase}_#{id}"
      rendering.merge(target: target)
    end
    private :_default_broadcast_target_options

    def broadcast_replace(**rendering)
      broadcast_replace_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_replace_later(**rendering)
      broadcast_replace_later_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_update(**rendering)
      broadcast_update_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_update_later(**rendering)
      broadcast_update_later_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_remove(**rendering)
      broadcast_remove_to(self, **_default_broadcast_target_options(rendering))
    end

    # Rails' `ActiveRecord::AttributeMethods#values_at(*methods)`: returns an
    # Array of values read via each attribute/method name in order.
    def values_at(*methods)
      methods.flatten.map { |method| public_send(method) }
    end

    # Rails' `ActiveRecord::Transactions#transaction` instance delegate
    # (`board.transaction { ... }` -> `Board.transaction { ... }`).
    def transaction(isolation: nil, requires_new: nil, joinable: true, &block)
      self.class.transaction(isolation: isolation, requires_new: requires_new, joinable: joinable, &block)
    end

    # Rails' `ActiveRecord::Inheritance::ClassMethods#polymorphic_name`: the
    # base class name stored in polymorphic `*_type` columns.
    def self.polymorphic_name
      respond_to?(:base_class) ? base_class.name : name
    end

    # Rails / turbo-rails `Turbo::Broadcastable::ClassMethods#suppressing_turbo_broadcasts`:
    # yields while suppressing model turbo broadcasts on the current thread.
    def self.suppressing_turbo_broadcasts(&block)
      return unless block_given?
      prev = Thread.current[:__rh_suppressing_turbo_broadcasts]
      Thread.current[:__rh_suppressing_turbo_broadcasts] = true
      yield
    ensure
      Thread.current[:__rh_suppressing_turbo_broadcasts] = prev
    end

    def self.suppressing_turbo_broadcasts?
      Thread.current[:__rh_suppressing_turbo_broadcasts] == true
    end

    # Parse stored String values for temporal (`Time` / `Date`) columns when
    # returned by Dirty readers (`attribute_in_database`, `attribute_before_last_save`,
    # `attribute_previously_was`, `saved_change_to_attribute`), matching column readers.
    def _cast_dirty_temporal(name, val)
      return val unless val.is_a?(String)
      sym = name.to_sym
      if self.class.schema_time_columns.include?(sym)
        ActiveSupport.present_db(ActiveSupport.parse_db_time(val))
      elsif self.class.respond_to?(:schema_date_columns) && self.class.schema_date_columns.include?(sym)
        ActiveSupport.parse_db_date(val)
      else
        val
      end
    end
    private :_cast_dirty_temporal

    # Rails' `attribute_in_database`: parse temporal columns' stored timestamp/date
    # strings into zoned `Time` / `Date` objects, matching `#slice` and column readers.
    def attribute_in_database(name)
      _cast_dirty_temporal(name, attribute_was(name.to_s))
    end

    if method_defined?(:attribute_previously_was)
      alias_method :_shared_attribute_previously_was, :attribute_previously_was

      def attribute_previously_was(name)
        _cast_dirty_temporal(name, _shared_attribute_previously_was(name.to_s))
      end
    end

    if method_defined?(:saved_change_to_attribute)
      alias_method :_shared_saved_change_to_attribute, :saved_change_to_attribute

      def saved_change_to_attribute(name)
        pair = _shared_saved_change_to_attribute(name.to_s)
        return nil if pair.nil?
        [_cast_dirty_temporal(name, pair[0]), _cast_dirty_temporal(name, pair[1])]
      end
    end

    # Bulk-insert / upsert SQL serialization: pass Arrays through `encode_written`
    # first (for PG array columns), a String through the column's type as the
    # shared body does, then JSON-encode remaining Hash/Array values (JSON /
    # `serialize ..., coder: JSON` columns) so `insert_all` writes valid JSON
    # instead of Ruby's `Hash#to_s` / `Array#to_s`.
    def self._written_sql(column, value)
      value = encode_written(column, value) if value.is_a?(Array)
      return _written_text_sql(column.to_sym, value) if value.is_a?(String)
      value = JSON.generate(value) if value.is_a?(Hash) || value.is_a?(Array)
      ActiveRecord.adapter.escape_value(value)
    end

    # Rails' `ActiveModel::Naming#model_name`: instance delegator to the class's
    # `model_name`, used by form helpers, polymorphic routes, and presenters.
    def model_name
      self.class.model_name
    end
  end

  class Connection
    # Rails' `DatabaseStatements#exec_query(sql, name = "SQL", binds = [], ...)`:
    # accept the optional log name and bind array, substituting binds through
    # `ActiveRecord::Base.sanitize_sql` when present.
    def exec_query(sql, _name = "SQL", binds = [], **_opts)
      query_sql = if binds.nil? || (binds.respond_to?(:empty?) && binds.empty?)
        sql
      else
        values = binds.map do |bind|
          if bind.respond_to?(:value_for_database)
            bind.value_for_database
          elsif bind.respond_to?(:value)
            bind.value
          else
            bind
          end
        end
        sql_s = sql.to_s
        unless values.length == 1 && values[0].is_a?(Hash)
          placeholders = sql_s.gsub(/'(?:''|[^'])*'|"(?:""|[^"])*"/, "").count("?")
          if placeholders != values.length
            raise ActiveRecord::StatementInvalid, "wrong number of bind variables (#{values.length} for #{placeholders}) in: #{sql_s}"
          end
        end
        ActiveRecord::Base.sanitize_sql([sql_s] + values)
      end
      execute(query_sql)
    end
  end

  # Support `update_columns` for columns added dynamically at runtime (e.g.
  # via `connection.add_column` + `reset_column_information` in migration tests)
  # that are not in the statically generated schema column list.
  module UpdateColumnsDynamicFallback
    def update_columns(attrs)
      return super unless attrs.is_a?(Hash) && !attrs.empty?
      static_cols = self.class.respond_to?(:schema_columns) ? self.class.schema_columns : nil
      return super if static_cols.nil?

      static_attrs = {}
      dynamic_attrs = {}
      live_cols = nil
      attrs.each do |k, v|
        sym = k.to_sym
        if static_cols.include?(sym)
          static_attrs[k] = v
        elsif sym == :touch
          live_cols ||= self.class.respond_to?(:column_names) ? self.class.column_names : []
          if live_cols.include?("touch")
            dynamic_attrs["touch"] = v
          else
            static_attrs[k] = v
          end
        else
          dynamic_attrs[k.to_s] = v
        end
      end
      return super if dynamic_attrs.empty?

      raise ActiveRecord::ActiveRecordError, "cannot update a new record" if new_record?
      _raise_readonly_record_error if respond_to?(:readonly?) && readonly?
      live_cols ||= self.class.respond_to?(:column_names) ? self.class.column_names : []
      dynamic_attrs.each_key do |col|
        unless live_cols.include?(col)
          raise ActiveRecord::StatementInvalid, "no such column: #{col}"
        end
      end

      adapter = ActiveRecord.adapter
      table_sql = self.class._table_sql
      pk_col = adapter.quote_column_name(self.class.primary_key.to_s)
      assignments = dynamic_attrs.map do |col, val|
        qcol = adapter.quote_column_name(col)
        qval = if val.nil?
          "NULL"
        elsif val == true
          "1"
        elsif val == false
          "0"
        elsif val.is_a?(Integer) || val.is_a?(Float)
          val.to_s
        elsif val.is_a?(Time)
          Db.escape_string(ActiveSupport.format_db_time(val))
        elsif defined?(Date) && val.is_a?(Date)
          Db.escape_string(val.iso8601)
        else
          Db.escape_string(val.to_s)
        end
        "#{qcol} = #{qval}"
      end
      pk_val = id.is_a?(Integer) ? id.to_s : Db.escape_string(id.to_s)
      sql = "UPDATE #{table_sql} SET #{assignments.join(", ")} WHERE #{pk_col} = #{pk_val}"
      if static_attrs.empty?
        Db.exec(sql)
      else
        self.class.transaction(requires_new: true) do
          super(static_attrs)
          Db.exec(sql)
        end
      end
      true
    end
  end
  Base.prepend(UpdateColumnsDynamicFallback)

  # Rails' `ActiveRecord::ConnectionAdapters::DatabaseStatements#delete(sql)`:
  # execute a DELETE statement and return the affected row count.
  if const_defined?(:Connection)
    class Connection
      def delete(sql, _name = nil, _binds = [])
        Db.exec(sql.to_s)
        Db.changes
      end unless method_defined?(:delete)
    end
  end
end

# Rails' `ActiveModel::Type` namespace (e.g. `ActiveModel::Type::Boolean.new.cast`),
# mirroring `ActiveRecord::Type` on CRuby.
module ActiveModel
  module Type
    class Value
      def cast(value)
        value
      end
    end unless const_defined?(:Value)

    class Boolean < Value
      FALSE_VALUES = [false, 0, "0", :"0", "f", :f, "F", :F, "false", :false, "FALSE", :FALSE, "off", :off, "OFF", :OFF].freeze

      def cast(value)
        return nil if value.nil? || value == ""
        !FALSE_VALUES.include?(value)
      end
    end unless const_defined?(:Boolean)

    class Integer < Value
      def cast(value)
        return nil if value.nil? || value == ""
        value.to_i
      end
    end unless const_defined?(:Integer)

    class Float < Value
      def cast(value)
        return nil if value.nil? || value == ""
        value.to_f
      end
    end unless const_defined?(:Float)

    class String < Value
      def cast(value)
        return nil if value.nil?
        value.to_s
      end
    end unless const_defined?(:String)

    def self.lookup(name, **_kwargs)
      case name.to_sym
      when :boolean then Boolean.new
      when :integer then Integer.new
      when :float then Float.new
      when :string then String.new
      else Value.new
      end
    end unless respond_to?(:lookup)
  end
end

# Not inside ActiveModel, where `Relation` names nothing and the prepend never ran.
module ActiveRecord
  # Tag `sql.active_record` notifications with `"<Model> Load"` while a
  # relation hydrates model rows, matching Rails' ActiveRecord::LogSubscriber.
  if const_defined?(:Relation)
    module RelationSqlLoadName
      def load_records
        prev = Thread.current[:__rh_sql_query_name]
        Thread.current[:__rh_sql_query_name] = "#{@model.name} Load" if @model && @model.respond_to?(:name)
        super
      ensure
        Thread.current[:__rh_sql_query_name] = prev
      end
    end
    Relation.prepend(RelationSqlLoadName)
  end
end

# Format `Time` binds in canonical UTC (`YYYY-MM-DD HH:MM:SS.ffffff`) and
# `Date` binds as ISO-8601 when quoting SQL literals for SQLite/Arel, so
# comparisons against stored UTC timestamp columns do not drift by local offset.
if defined?(Arel::Nodes) && Arel::Nodes.respond_to?(:quote_scalar)
  module ArelQuoteScalarTemporal
    def quote_scalar(value)
      if value.is_a?(Time)
        return Db.escape_string(ActiveSupport.format_db_time(value))
      elsif defined?(Date) && value.is_a?(Date)
        return Db.escape_string(value.iso8601)
      end
      super
    end
  end
  Arel::Nodes.singleton_class.prepend(ArelQuoteScalarTemporal)
end

# Honor `Thread.current[:__rh_sql_query_name]` in `sql.active_record` payloads
# across every publish path (`Notifications.sql`, `sql_publish`, and request
# timing hooks) without altering arity or duplicating timing logic.
if defined?(ActiveSupport::Notifications)
  module ActiveSupportNotificationsSqlName
    def publish(name, started, finished, payload)
      if name == "sql.active_record" && payload.is_a?(Hash) && (payload[:name].nil? || payload[:name] == "SQL")
        query_name = Thread.current[:__rh_sql_query_name]
        if query_name && query_name != "SQL"
          payload = payload.merge(name: query_name)
        end
      end
      super(name, started, finished, payload)
    end
  end
  ActiveSupport::Notifications.singleton_class.prepend(ActiveSupportNotificationsSqlName)
end

# Preserve the receiver's explicit `TimeZone` (set by `in_time_zone` /
# `TimeZone#local`) or fixed UTC offset across calendar arithmetic and
# day/month/year boundary helpers, matching Rails' `TimeWithZone`. Loaded here
# (after `active_support_ext.rb` and `active_support_calendar.rb`).
if defined?(ActiveSupport)
  module ActiveSupport
    def self.local_time_in_zone(zone, y, mo, d, h, mi, s, nsec)
      guess = Time.utc(y, mo, d, h, mi, s).to_i
      epoch = guess - zone.offset_at(guess - zone.offset_at(guess))
      if epoch + zone.offset_at(epoch) != guess
        later = guess
        tries = 0
        while epoch + zone.offset_at(epoch) != later && tries < 24
          later += 3600
          epoch = later - zone.offset_at(later - zone.offset_at(later))
          tries += 1
        end
      else
        [3600, 1800].each do |step|
          earlier = epoch - step
          if earlier + zone.offset_at(earlier) == guess
            epoch = earlier
            break
          end
        end
      end
      present_in_zone(Time.at(epoch, nsec, :nsec), zone)
    end

    def self.present_in_zone(t, zone)
      res = if ActiveSupport::JSON.utc_zone_name?(zone.name)
        t.getutc
      else
        t.getlocal(zone.offset_at(t.to_i))
      end
      res.instance_variable_set(:@__rh_zone, zone) unless res.frozen?
      res
    end

    def self.in_time_zone(t, zone)
      resolved = if zone.nil?
        current_zone
      elsif zone.respond_to?(:offset_at)
        zone
      else
        find_zone!(zone.respond_to?(:name) ? zone.name : zone.to_s)
      end
      if t.is_a?(Date) && !t.is_a?(Time)
        return resolved ? local_time_in_zone(resolved, t.year, t.month, t.day, 0, 0, 0, 0) : Time.local(t.year, t.month, t.day, 0, 0, 0)
      end
      resolved.nil? ? t.getlocal : present_in_zone(t, resolved)
    end

    def self.time_in_zone_of(t, y, mo, d, h, mi, s, nsec)
      zone = t.instance_variable_defined?(:@__rh_zone) ? t.instance_variable_get(:@__rh_zone) : nil
      return local_time_in_zone(zone, y, mo, d, h, mi, s, nsec) unless zone.nil?
      if t.utc?
        return Time.at(Time.utc(y, mo, d, h, mi, s).to_i, nsec, :nsec).getutc
      end
      cz = current_zone
      if !cz.nil? && cz.offset_at(t.to_i) == t.utc_offset
        return local_time_in_zone(cz, y, mo, d, h, mi, s, nsec)
      end
      Time.at(Time.utc(y, mo, d, h, mi, s).to_i - t.utc_offset, nsec, :nsec).getlocal(t.utc_offset)
    end

    def self.days_since(t, n = 1)
      d = Date.new(t.year, t.month, t.day) + n
      time_in_zone_of(t, d.year, d.month, d.day, t.hour, t.min, t.sec, t.nsec)
    end

    def self.months_since(t, n = 1)
      total = t.year * 12 + t.month - 1 + n
      y = total / 12
      m = total % 12 + 1
      last = days_in_month(y, m)
      time_in_zone_of(t, y, m, t.day > last ? last : t.day, t.hour, t.min, t.sec, t.nsec)
    end

    def self.beginning_of_minute(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, t.min, 0, 0)
    end

    def self.end_of_minute(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, t.min, 59, 999_999_999)
    end

    def self.beginning_of_hour(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, 0, 0, 0)
    end

    def self.end_of_hour(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, 59, 59, 999_999_999)
    end

    def self.beginning_of_day(t)
      time_in_zone_of(t, t.year, t.month, t.day, 0, 0, 0, 0)
    end

    def self.end_of_day(t)
      time_in_zone_of(t, t.year, t.month, t.day, 23, 59, 59, 999_999_999)
    end

    def self.noon(t)
      time_in_zone_of(t, t.year, t.month, t.day, 12, 0, 0, 0)
    end

    def self.beginning_of_week(t, start = 1)
      d = Date.new(t.year, t.month, t.day) - ((t.wday + 7 - start) % 7)
      time_in_zone_of(t, d.year, d.month, d.day, 0, 0, 0, 0)
    end

    def self.end_of_week(t, start = 1)
      end_of_day(days_since(beginning_of_week(t, start), 6))
    end

    def self.beginning_of_month(t)
      time_in_zone_of(t, t.year, t.month, 1, 0, 0, 0, 0)
    end

    def self.end_of_month(t)
      time_in_zone_of(t, t.year, t.month, days_in_month(t.year, t.month), 23, 59, 59, 999_999_999)
    end

    def self.beginning_of_year(t)
      time_in_zone_of(t, t.year, 1, 1, 0, 0, 0, 0)
    end

    def self.end_of_year(t)
      time_in_zone_of(t, t.year, 12, 31, 23, 59, 59, 999_999_999)
    end

    def self.change_time(time, year, month, day, hour, min, sec, usec, nsec)
      new_year = year.nil? ? time.year : year
      new_month = month.nil? ? time.month : month
      new_day = day.nil? ? time.day : day
      new_hour = hour.nil? ? time.hour : hour
      new_min = min.nil? ? (hour.nil? ? time.min : 0) : min
      new_sec = sec.nil? ? (hour.nil? && min.nil? ? time.sec : 0) : sec
      raise ArgumentError, "Can't change both :nsec and :usec at the same time" unless nsec.nil? || usec.nil?
      new_nsec = time.nsec
      new_nsec = 0 unless hour.nil? && min.nil? && sec.nil?
      new_nsec = usec * 1000 unless usec.nil?
      new_nsec = nsec unless nsec.nil?
      raise ArgumentError, "argument out of range" if new_nsec < 0 || new_nsec >= 1_000_000_000
      time_in_zone_of(time, new_year, new_month, new_day, new_hour, new_min, new_sec, new_nsec)
    end
  end

  if ActiveSupport.const_defined?(:TimeZone)
    class ActiveSupport::TimeZone
      def self.[](arg)
        lookup(arg)
      end unless respond_to?(:[])

      def local(*args)
        t = Time.utc(*args)
        ActiveSupport.local_time_in_zone(@data, t.year, t.month, t.day, t.hour, t.min, t.sec, t.nsec)
      end unless method_defined?(:local)

      def at(*args)
        ActiveSupport.present_in_zone(Time.at(*args), @data)
      end unless method_defined?(:at)
    end

    module ActiveSupportTimeZoneLocalTag
      def local(*args)
        res = super
        data = instance_variable_get(:@data)
        res.instance_variable_set(:@__rh_zone, data) if res.is_a?(Time) && !res.frozen? && data
        res
      end
    end
    ActiveSupport::TimeZone.prepend(ActiveSupportTimeZoneLocalTag)
  end
end

# Rails' `Date#in_time_zone(zone = Time.zone)`: midnight of this civil date
# in the requested zone (or current zone when omitted; nil returns self).
class Date
  unless method_defined?(:in_time_zone)
    def in_time_zone(zone = :__rh_current_zone)
      return self if zone.nil?
      zone_arg = zone == :__rh_current_zone ? nil : zone
      ActiveSupport.in_time_zone(self, zone_arg)
    end
  end
end

# Pathname-compatible file/path helpers on `Rails::AppPath` (`Rails.root` /
# `Rails.root.join(...)`) on CRuby.
if defined?(Rails::AppPath)
  require "pathname"
  module Rails
    class AppPath
      def to_pathname
        Pathname.new(@base)
      end

      def file?
        File.file?(@base)
      end

      def directory?
        File.directory?(@base)
      end

      def executable?
        File.executable?(@base)
      end

      def readable?
        File.readable?(@base)
      end

      def symlink?
        File.symlink?(@base)
      end

      def size
        File.size(@base)
      end

      def read(*args, **kwargs)
        File.read(@base, *args, **kwargs)
      end

      def binread(*args)
        File.binread(@base, *args)
      end

      def mtime
        File.mtime(@base)
      end

      def extname
        File.extname(@base)
      end

      def basename(*args)
        Pathname.new(File.basename(@base, *args))
      end

      def dirname
        AppPath.new(File.dirname(@base))
      end

      def cleanpath
        AppPath.new(to_pathname.cleanpath.to_s)
      end

      def realpath
        AppPath.new(File.realpath(@base))
      end

      def children(with_directory = true)
        to_pathname.children(with_directory)
      end

      def relative_path_from(base_directory)
        to_pathname.relative_path_from(Pathname.new(base_directory.to_s))
      end
    end
  end
end

module ActiveRecord
  # CRuby `instantiation.active_record` instrumentation for generated model
  # hydration paths (`_hydrate_all` and direct `from_stmt` readers). Zero
  # allocation when no listener is subscribed to `"instantiation.active_record"`.
  module HydrateAllInstrumentation
    def _hydrate_all(sql)
      listening = defined?(ActiveSupport::Notifications) &&
                  ActiveSupport::Notifications.respond_to?(:listening?) &&
                  ActiveSupport::Notifications.listening?("instantiation.active_record")
      start = listening ? ActiveSupport::Notifications.monotonic_now : nil
      prev = Thread.current[:__rh_instantiation_batched]
      Thread.current[:__rh_instantiation_batched] = true
      begin
        results = super
      ensure
        Thread.current[:__rh_instantiation_batched] = prev
      end
      if listening && results.is_a?(Array) && !results.empty?
        ActiveSupport::Notifications.publish(
          "instantiation.active_record",
          start,
          ActiveSupport::Notifications.monotonic_now,
          { record_count: results.length, class_name: name }
        )
      end
      results
    end
  end

  module FromStmtInstrumentation
    def from_stmt(stmt)
      listening = !Thread.current[:__rh_instantiation_batched] &&
                  defined?(ActiveSupport::Notifications) &&
                  ActiveSupport::Notifications.respond_to?(:listening?) &&
                  ActiveSupport::Notifications.listening?("instantiation.active_record")
      start = listening ? ActiveSupport::Notifications.monotonic_now : nil
      rec = super
      if listening && !rec.nil?
        ActiveSupport::Notifications.publish(
          "instantiation.active_record",
          start,
          ActiveSupport::Notifications.monotonic_now,
          { record_count: 1, class_name: name }
        )
      end
      rec
    end
  end

  class Base
    @cruby_subclasses = []

    class << self
      def _cruby_subclasses
        ActiveRecord::Base.instance_variable_get(:@cruby_subclasses)
      end

      def _cruby_models_for_table(table)
        t = table.to_s
        _cruby_subclasses.select do |klass|
          next false unless klass.respond_to?(:table_name)
          begin
            klass.table_name.to_s == t
          rescue NotImplementedError
            false
          end
        end
      end

      def inherited(subclass)
        super
        subs = ActiveRecord::Base.instance_variable_get(:@cruby_subclasses)
        subs << subclass unless subs.include?(subclass)
      end

      def singleton_method_added(method_name)
        super
        if method_name == :_hydrate_all && !@_cruby_hydrate_all_hooked
          @_cruby_hydrate_all_hooked = true
          singleton_class.prepend(ActiveRecord::HydrateAllInstrumentation)
        elsif method_name == :from_stmt && !@_cruby_from_stmt_hooked
          @_cruby_from_stmt_hooked = true
          singleton_class.prepend(ActiveRecord::FromStmtInstrumentation)
        end
      end
    end
  end

  class Connection
    # Rails' `DatabaseStatements#select_rows(sql, name = nil, binds = [])`:
    # return positional value Arrays in SQL projection order directly from the
    # prepared statement rather than via `Hash#values`, so queries selecting two
    # identically-named columns from joined tables (e.g. `a.wip, b.wip, c.count`)
    # keep every projected column instead of collapsing colliding Hash keys.
    def select_rows(sql, _name = nil, binds = [])
      query_sql = if binds.nil? || (binds.respond_to?(:empty?) && binds.empty?)
        sql.to_s
      else
        values = binds.map do |bind|
          if bind.respond_to?(:value_for_database)
            bind.value_for_database
          elsif bind.respond_to?(:value)
            bind.value
          else
            bind
          end
        end
        ActiveRecord::Base.sanitize_sql([sql.to_s] + values)
      end
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        stmt = if defined?(SqliteAdapter::DML_QUERY) && query_sql.match?(SqliteAdapter::DML_QUERY)
          Db.exec_returning(ActiveRecord::Relation.inline_sql(query_sql))
        else
          Db.prepare(query_sql)
        end
        rows = []
        begin
          ncols = Db.column_count(stmt)
          while Db.step?(stmt)
            row = Array.new(ncols)
            i = 0
            while i < ncols
              row[i] = Db.column_value(stmt, i)
              i += 1
            end
            rows << row
          end
        ensure
          Db.finalize(stmt)
        end
        rows
      ensure
        Db.leave_slot if @slot != -1
      end
    end
  end
end

# Rails' `GlobalID.app` and `GlobalID::Locator.use` custom locator registry on
# CRuby, including `BaseLocator`, `UnscopedLocator`, and consultation from
# `GlobalID::Locator.locate` / `locate_signed` / `ActionText::Attachable.locate`.
module GlobalID
  def self.app
    @app || (defined?(Rails) && Rails.respond_to?(:application) ? Rails.application.global_id_app : "app")
  end

  def self.app=(name)
    @app = name.nil? ? nil : name.to_s
  end

  module Locator
    class ParsedGid
      attr_reader :app, :model_name, :model_id

      def initialize(app, model_name, model_id)
        @app = app.to_s
        @model_name = model_name.to_s
        @model_id = model_id.to_s
      end

      def model_class
        klass = Object.const_get(@model_name)
        return klass if klass.is_a?(Class) && defined?(ActiveRecord::Base) && klass < ActiveRecord::Base
        return klass if klass.is_a?(Class) && defined?(ActiveStorage::Blob) && klass <= ActiveStorage::Blob
        nil
      rescue NameError
        nil
      end

      def to_s
        "gid://#{@app}/#{@model_name}/#{@model_id}"
      end
      alias_method :uri, :to_s

      def ==(other)
        other.respond_to?(:to_s) && to_s == other.to_s
      end
    end

    class BaseLocator
      def locate(gid, options = {})
        klass = gid.model_class
        return nil if klass.nil?
        id = GlobalID::Locator.cast_id(gid.model_id.to_s)
        if options.is_a?(Hash) && options[:includes] && klass.respond_to?(:includes)
          klass.includes(options[:includes]).find(id)
        else
          klass.find(id)
        end
      end

      def locate_many(gids, options = {})
        gids.map { |gid| locate(gid, options) }
      end
    end

    class UnscopedLocator < BaseLocator
      def locate(gid, options = {})
        klass = gid.model_class
        return nil if klass.nil?
        if klass.respond_to?(:unscoped)
          klass.unscoped { super }
        else
          super
        end
      end
    end

    class BlockLocator
      def initialize(block)
        @block = block
      end

      def locate(gid, options = {})
        @block.arity == 1 ? @block.call(gid) : @block.call(gid, options)
      end
    end

    class << self
      def locators
        @locators ||= {}
      end

      def use(app, locator = nil, &locator_block)
        raise ArgumentError, "No locator provided. Pass a locator or a block." unless locator || locator_block
        locators[app.to_s.downcase] = locator || BlockLocator.new(locator_block)
      end

      def find_locator(app)
        locators[app.to_s.downcase]
      end

      alias_method :_rh_shared_locate, :locate if method_defined?(:locate)
      alias_method :_rh_shared_locate_signed, :locate_signed if method_defined?(:locate_signed)

      def _rh_parse_gid_input(gid_param)
        if gid_param.respond_to?(:app) && gid_param.respond_to?(:model_name) && gid_param.respond_to?(:model_id)
          return ParsedGid.new(gid_param.app, gid_param.model_name, gid_param.model_id)
        end
        raw = gid_param.to_s
        parts = raw.start_with?("gid://") ? parts_from_uri(raw) : parts_from(raw)
        return nil if parts.nil?
        ParsedGid.new(parts[0], parts[1], parts[2])
      end

      def _rh_only_allows?(gid, only)
        return true if only.nil?
        allowed = only.is_a?(Array) ? only : [only]
        klass = gid.model_class
        allowed.any? do |entry|
          gid.model_name == entry.name || (klass && entry.is_a?(Module) && klass <= entry)
        end
      end

      def locate(gid_param, only: nil, **options)
        gid = _rh_parse_gid_input(gid_param)
        return nil if gid.nil?
        return nil unless _rh_only_allows?(gid, only)
        if (custom = find_locator(gid.app))
          return custom.locate(gid, options)
        end
        if only.is_a?(Class)
          return only.find(cast_id(gid.model_id))
        end
        BaseLocator.new.locate(gid, options)
      end

      def locate_signed(sgid, only: nil, **options)
        purpose = options[:for]
        parts = parts_from_signed(sgid, purpose)
        return nil if parts.nil?
        gid = ParsedGid.new(parts[0], parts[1], parts[2])
        return nil unless _rh_only_allows?(gid, only)
        if (custom = find_locator(gid.app))
          return custom.locate(gid, options)
        end
        if only.is_a?(Class)
          return only.find(cast_id(gid.model_id))
        end
        BaseLocator.new.locate(gid, options)
      end
    end
  end
end

if defined?(ActionText::Attachable)
  module ActionText
    module Attachable
      class << self
        alias_method :_rh_generated_locate, :locate if method_defined?(:locate)

        def locate(model_name, id)
          app = GlobalID.app
          if (custom = GlobalID::Locator.find_locator(app))
            gid = GlobalID::Locator::ParsedGid.new(app, model_name, id.to_s)
            begin
              return custom.locate(gid, {})
            rescue ActiveRecord::RecordNotFound
              return nil
            end
          end
          respond_to?(:_rh_generated_locate) ? _rh_generated_locate(model_name, id) : nil
        end
      end
    end
  end
end

# Memoize `Rails.env` (keyed by environment name), `Rails.application`, and
# `Rails::Application#config` on CRuby so stubs such as
# `Rails.env.stub(:development?, true)` and
# `Rails.application.config.stub(:enable_reloading, true)` target the live
# object read by app code, matching Rails.
if defined?(Rails)
  module Rails
    class << self
      def env
        name = self.env_name
        key = name.nil? || name.empty? ? "development" : name
        (@_cruby_envs ||= {})[key] ||= Env.new(key)
      end

      def application
        @_cruby_application ||= Application.new
      end
    end

    class Application
      def config
        @_cruby_config ||= FrameworkConfig.new
      end
    end
  end
end

module ActiveRecord
  class Connection
    # Rails' `ActiveRecord::ConnectionAdapters::DatabaseStatements#select_one`:
    # returns the first row as a column-name Hash, or `nil` when no row matches.
    def select_one(sql, _name = nil)
      select_all(sql).to_a.first
    end
  end
end
