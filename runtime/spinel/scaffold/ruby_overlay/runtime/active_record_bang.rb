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
    end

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

    # Rails' `ActiveRecord::Base#association(name)` for preloaded-state inspection
    # (`record.association(:items).loaded?`, `.target`, `.reader`, `.reset`), backed
    # by the `@<name>_loaded` and `@<name>_cache` slots emitted by model lowering.
    def association(name)
      ActiveRecord::Associations::AssociationProxy.new(self, name)
    end

    # Turbo::Broadcastable instance helpers delegating to `Turbo::StreamsChannel`.
    def broadcast_refresh(**attributes)
      broadcast_refresh_to(self, **attributes)
    end

    def broadcast_refresh_later(**attributes)
      broadcast_refresh_later_to(self, **attributes)
    end

    def broadcast_refresh_to(*streamables, **attributes)
      return nil unless defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_refresh_to(*streamables, **attributes)
    end

    def broadcast_refresh_later_to(*streamables, **attributes)
      return nil unless defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_refresh_later_to(*streamables, **attributes)
    end
  end

  module Associations
    class AssociationProxy
      def initialize(owner, name)
        @owner = owner
        @name = name.to_s
      end

      def loaded?
        !!@owner.instance_variable_get(:"@#{@name}_loaded")
      end

      def target
        loaded? ? @owner.instance_variable_get(:"@#{@name}_cache") : nil
      end

      def target=(value)
        @owner.instance_variable_set(:"@#{@name}_cache", value)
        @owner.instance_variable_set(:"@#{@name}_loaded", true)
      end

      def reader
        @owner.public_send(@name)
      end

      def reset
        @owner.instance_variable_set(:"@#{@name}_loaded", false)
        @owner.instance_variable_set(:"@#{@name}_cache", nil)
        nil
      end
    end
  end
end
