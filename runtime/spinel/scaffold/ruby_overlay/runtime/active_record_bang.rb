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

      def messages
        ActiveSupport.errors_messages(@record.error_details)
      end

      def full_messages
        to_a
      end

      def clear
        @record.error_details.clear
        super
      end

      def objects
        @record.error_details
      end

      def where(attribute, type = nil, **_options)
        attr = attribute.to_s
        if type.nil?
          @record.error_details.select { |e| e.attribute == attr }
        else
          symbolic = type.is_a?(Symbol)
          kind = type.to_s
          @record.error_details.select { |e| e.attribute == attr && e.symbolic == symbolic && e.kind == kind }
        end
      end

      def of_kind?(attribute, type = :invalid)
        where(attribute, type).any?
      end

      def added?(attribute, type = :invalid, **options)
        where(attribute, type, **options).any?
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
          (out[e.attribute.to_sym] ||= []) << { error: e.type }
        end
        out
      end

      def merge!(other)
        if other.respond_to?(:objects)
          other.objects.each do |e|
            self << e.full_message
            @record.error_details << e
          end
        elsif other.respond_to?(:each)
          other.each { |m| add(:base, m.to_s) }
        end
        self
      end

      def import(error, override_options = {})
        attr = (override_options[:attribute] || error.attribute).to_s
        type = override_options.key?(:type) ? override_options[:type] : error.type
        add(attr, type, message: error.message)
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
        full = if attr == "base"
          msg
        else
          human = @record.class.respond_to?(:human_attribute_name) ? @record.class.human_attribute_name(attr) : ActiveSupport.humanize(attr.tr(".", "_"))
          "#{human} #{msg}"
        end
        self << full
        optionless = options.all? { |k, _| k == :message || k == :strict }
        detail = ActiveRecord::ErrorDetail.new(attr, kind, msg, full, symbolic, optionless)
        @record.error_details << detail
        detail
      end

      private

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

    def broadcast_replace(**rendering)
      broadcast_replace_to(self, **rendering)
    end

    def broadcast_replace_later(**rendering)
      broadcast_replace_later_to(self, **rendering)
    end

    def broadcast_update(**rendering)
      broadcast_update_to(self, **rendering)
    end

    def broadcast_update_later(**rendering)
      broadcast_update_later_to(self, **rendering)
    end

    def broadcast_remove(**rendering)
      broadcast_remove_to(self, **rendering)
    end
  end
end
