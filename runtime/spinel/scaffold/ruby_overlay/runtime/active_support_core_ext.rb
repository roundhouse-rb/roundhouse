# frozen_string_literal: true
# CRuby-only ActiveSupport core extensions (Object / String / Array).
#
# The reopened-builtin surface the lobsters corpus actually calls —
# ActiveSupport itself ships these as core_ext monkey-patches, so the
# CRuby overlay mirrors that shape. Reopening builtins is overlay-only
# (the shared transpiled runtime can't); strict targets get typed
# lowerings for these when lobsters comes up on them.
#
# Inflection here is the rule subset the corpus words exercise
# (story→stories, category→categories, comment→comments, …), not
# ActiveSupport's full irregular/uncountable tables.

class Object
  # `blank?`/`present?` (core_ext/object/blank.rb). The generic form
  # covers nil (!nil → true), false, numerics, and containers via
  # `empty?`. lobsters calls `present?` ~113 times.
  def blank?
    respond_to?(:empty?) ? !!empty? : !self
  end

  def present?
    !blank?
  end

  # `presence` (core_ext/object/blank.rb): the receiver when present,
  # else nil — the `url.presence || fallback` idiom.
  def presence
    present? ? self : nil
  end

  # `to_param` (core_ext/object/to_param): the URL-segment form of a
  # value, `to_s` by default. Models with a custom `to_param` (lobsters'
  # Domain routes on its name) override this; generated route helpers
  # call it on every segment arg.
  def to_param
    to_s
  end

  # `deep_dup` (core_ext/object/deep_dup.rb) on a receiver inference
  # could not type; a typed Hash/Array is grounded to the same function
  # by `lower::symbolize_keys`.
  def deep_dup
    ActiveSupport.deep_dup(self)
  end
end

# `compact_blank` (core_ext/enumerable.rb + core_ext/hash.rb) — the
# blank family's collection form, and the one member of it `lower::blank`
# cannot always ground.
#
# That pass rewrites `xs.compact_blank` through the ELEMENT type and
# files a `blank_unlowered` diagnostic when the element is untyped,
# saying in as many words that "the CRuby overlay serves it at
# runtime". It did not: nothing here defined the method, so the ledger
# entry promised a fallback that raised NoMethodError. campfire's
# `sessions.pluck(:ip_address).compact_blank` (a concern body, where
# `self` is not yet typed) is the site that showed it.
#
# Enumerable, not Array: Rails defines it there, so a Hash keeps its
# own pair-shaped override below and every other collection gets the
# element form.
module Enumerable
  def compact_blank
    reject(&:blank?)
  end

  def many?(&block)
    cnt = 0
    if block
      any? do |*elements|
        cnt += 1 if yield(*elements)
        cnt > 1
      end
    else
      any? { (cnt += 1) > 1 }
    end
  end

  def exclude?(object)
    !include?(object)
  end
end

class Hash
  # Rails rejects on the VALUE and keeps the key — `{ host: nil,
  # protocol: "https" }.compact_blank` is `{ protocol: "https" }`,
  # which is how campfire's `SetCurrentRequest` builds default_url_options.
  def compact_blank
    reject { |_k, v| v.blank? }
  end

  # Rails' `Hash#to_query(namespace = nil)` (core_ext/object/to_query.rb),
  # delegating to the ruby family's nested/sorted query serializer.
  def to_query(namespace = nil)
    ActionView::ViewHelpers.to_query_pairs(self, namespace.nil? ? "" : namespace.to_s)
  end
end

# A string an app has explicitly marked html-safe (`raw(...)`,
# `.html_safe`) — the overlay's ActiveSupport::SafeBuffer equivalent.
# The only behavior it adds is `html_safe?` returning true, which the
# overlay's escape-aware `html_escape` honors (see
# action_view_safe_buffer.rb). Escaping is still decided positionally
# at emit time wherever the walker can see the producer; SafeString
# carries safety across the value boundaries it can't — a `raw()`
# label threaded through an app helper's parameter into `link_to`, or
# a model method that ends in `.html_safe` (lobsters' Hat#to_html_label).
class Object
  def html_safe?
    false
  end unless method_defined?(:html_safe?)
end

class Numeric
  def html_safe?
    true
  end
end

class SafeString < String
  def initialize(value)
    super(value)
    @html_safe = true
  end

  def html_safe?
    @html_safe
  end

  def html_safe
    @html_safe = true
    self
  end

  # Rails' SafeBuffer marks itself unsafe when squish! invokes gsub! or
  # strip!, even when neither call changes the contents.
  def squish!
    super
    @html_safe = false
    self
  end

  # String#to_s on a subclass returns a plain String copy; safety must
  # survive the `.to_s` coercions the emit sprinkles on helper args.
  def to_s
    self
  end

  # Rails' `SafeBuffer#safe_concat`: appended as it is, the buffer still safe.
  def safe_concat(value)
    String.instance_method(:concat).bind_call(self, value.to_s)
  end

  # Rails' `SafeBuffer#<<` / `concat` / `replace` / `insert` / `prepend` / `[]=`:
  # escape untrusted writes while the buffer is safe, matching `safe_string_spinel.rb`.
  def <<(other)
    return super unless html_safe?
    super(ActionView::ViewHelpers.html_escape(other))
  end

  def concat(*others)
    return super unless html_safe?
    super(*others.map { |o| ActionView::ViewHelpers.html_escape(o) })
  end

  def replace(other)
    return super unless html_safe?
    super(ActionView::ViewHelpers.html_escape(other))
  end

  def insert(index, other)
    return super unless html_safe?
    super(index, ActionView::ViewHelpers.html_escape(other))
  end

  def prepend(*others)
    return super unless html_safe?
    super(*others.map { |o| ActionView::ViewHelpers.html_escape(o) })
  end

  def []=(*args)
    return super unless html_safe?
    val = args.pop
    super(*args, ActionView::ViewHelpers.html_escape(val))
  end

  # Rails' SafeBuffer marks itself unsafe on in-place mutations (`UNSAFE_STRING_METHODS`
  # and `bytesplice`) so untrusted replacements cannot bypass escaping.
  UNSAFE_STRING_METHODS = %w[
    capitalize chomp chop delete delete_prefix delete_suffix
    downcase lstrip next reverse rstrip scrub squeeze strip
    succ swapcase tr tr_s unicode_normalize upcase
  ].freeze

  UNSAFE_STRING_METHODS.each do |unsafe_method|
    next unless String.method_defined?(:"#{unsafe_method}!")
    define_method(:"#{unsafe_method}!") do |*args|
      @html_safe = false
      super(*args)
    end
  end

  def bytesplice(*args)
    @html_safe = false
    super
  end

  # Rails' SafeBuffer marks itself unsafe on in-place pattern replacements
  # while forwarding `$~` to replacement blocks so `$1` and `Regexp.last_match`
  # match inherited String#sub! / #gsub!.
  def sub!(*args, &block)
    @html_safe = false
    if block
      super(*args) do |*params|
        set_block_back_references(block, $~)
        block.call(*params)
      end
    else
      super
    end
  end

  def gsub!(*args, &block)
    @html_safe = false
    if block
      super(*args) do |*params|
        set_block_back_references(block, $~)
        block.call(*params)
      end
    else
      super
    end
  end

  # Rails' `SafeBuffer#+`: still safe, the other side escaped unless it is safe too (a builder's `label + text_field`).
  def +(other)
    return String.new(self) + other.to_s unless html_safe?
    SafeString.new(String.new(self) + ActionView::ViewHelpers.html_escape(other))
  end

  private

  def set_block_back_references(block, match_data)
    block.binding.eval("proc { |m| $~ = m }").call(match_data)
  rescue ArgumentError
    # C-level Proc has no Ruby binding.
  end
end

class String
  # Not only rewritten at emit: a receiver a gem hands the app is untyped (lobsters' rack-attack `request.path.starts_with?`).
  alias_method :starts_with?, :start_with? unless method_defined?(:starts_with?)
  alias_method :ends_with?, :end_with? unless method_defined?(:ends_with?)

  # AS specializes String#blank? to treat whitespace-only as blank.
  def blank?
    empty? || match?(/\A[[:space:]]*\z/)
  end

  # Rails' non-destructive form returns a squished copy (and marks a SafeString unsafe).
  def squish
    dup.squish!
  end

  # Rails' destructive form returns the receiver even when unchanged.
  def squish!
    gsub!(/[[:space:]]+/, " ")
    strip!
    self
  end

  # AS `truncate` (core_ext/string/filters.rb) for a receiver the
  # lowering could not prove a String. A typed one is grounded to
  # `ActiveSupport.truncate`; this reopen also takes Rails' Regexp
  # separator, which CRuby's `rindex` answers.
  def truncate(truncate_to, options = {})
    return dup unless length > truncate_to

    omission = options[:omission] || "..."
    room = truncate_to - omission.length
    return omission.dup if room <= 0

    stop = options[:separator] ? (rindex(options[:separator], room) || room) : room
    +"#{self[0, stop]}#{omission}"
  end

  # AS `truncate_words` (core_ext/string/filters.rb) for a receiver the
  # lowering could not prove a String. A typed one with the default
  # separator is grounded to `ActiveSupport.truncate_words`.
  def truncate_words(words_count, options = {})
    sep = options[:separator] || /\s+/
    sep = Regexp.escape(sep.to_s) unless sep.is_a?(Regexp)
    if self =~ /\A((?>.+?#{sep}){#{words_count - 1}}.+?)#{sep}.*/m
      $1 + (options[:omission] || "...")
    else
      dup
    end
  end

  # Not `options[:omission] || "…"`: AS reads an explicit `omission: nil` as no omission.
  def truncate_bytes(truncate_to, omission: "\u2026")
    ActiveSupport.truncate_bytes(self, truncate_to, omission)
  end

  # `html_safe` promotes to the marked type; plain strings answer
  # `html_safe?` false so the escape-aware `html_escape` escapes them.
  # (Both were identity/true in the earlier positional-only world —
  # nothing consumed `html_safe?` then; the SafeString-aware
  # html_escape override is its first consumer.)
  def html_safe
    SafeString.new(self)
  end

  def html_safe?
    false
  end

  # `'story'.pluralize(count)` — singular when count == 1, else the
  # plural form. Every corpus call site passes a count; the inflection
  # applies to the string's tail, matching AS ("#{n} story".pluralize(n)
  # → "2 stories"). A trailing "s" is treated as already-plural
  # (idempotent, like AS's /s$/ → "s" rule).
  def pluralize(count = nil)
    return self if count == 1
    if match?(/([^aeiouy]|qu)y\z/i)
      sub(/y\z/i, "ies")
    elsif end_with?("s")
      self
    elsif match?(/(x|z|ch|sh)\z/i)
      "#{self}es"
    else
      "#{self}s"
    end
  end

  def singularize
    if match?(/([^aeiouy]|qu)ies\z/i)
      sub(/ies\z/i, "y")
    elsif match?(/(s|x|z|ch|sh)es\z/i)
      sub(/es\z/i, "")
    elsif end_with?("s") && !end_with?("ss")
      sub(/s\z/i, "")
    else
      self
    end
  end

  # AS `upcase_first` / `downcase_first` for receivers inference could not
  # prove a String; typed String calls lower directly to `ActiveSupport.upcase_first`.
  def upcase_first
    return +"" if empty?
    self[0].upcase + self[1..].to_s
  end

  def downcase_first
    return +"" if empty?
    self[0].downcase + self[1..].to_s
  end

  # AS `parameterize`: downcase, squash non-alphanumerics to the
  # separator, collapse runs, trim edges. (No transliteration pass —
  # the corpus titles are ASCII; non-ASCII chars drop like Rails'
  # post-transliterate "?" placeholders do under gsub.)
  def parameterize(separator: "-")
    # Default-separator fast path: literal regexes are compiled once and
    # cached per call-site, where the general path below rebuilds two
    # regexes from `Regexp.escape(separator)` on every call. `separator`
    # is "-" for essentially every caller (Story#title_as_url et al.),
    # so this halves both the time and the allocations of the hottest
    # parameterize sites while staying byte-identical.
    if separator == "-"
      return downcase
        .gsub(/[^a-z0-9\-_]+/, "-")
        .gsub(/-{2,}/, "-")
        .gsub(/\A-|-\z/, "")
    end
    downcase
      .gsub(/[^a-z0-9\-_]+/, separator)
      .gsub(/#{Regexp.escape(separator)}{2,}/, separator)
      .gsub(/\A#{Regexp.escape(separator)}|#{Regexp.escape(separator)}\z/, "")
  end
end

class Array
  # AS `to_sentence` with its three connector options, :en defaults:
  # "a", "a and b", "a, b, and c".
  def to_sentence(words_connector: ", ", two_words_connector: " and ", last_word_connector: ", and ")
    case length
    when 0 then ""
    when 1 then self[0].to_s
    when 2 then "#{self[0]}#{two_words_connector}#{self[1]}"
    else "#{self[0..-2].join(words_connector)}#{last_word_connector}#{self[-1]}"
    end
  end

  # AS's ordinal readers (core_ext/array/access.rb). Rails ships
  # `second` through `fifth` plus `forty_two`; the corpus reaches
  # `third` (campfire's `messages_controller_test` pages relative to
  # `@messages.third`), and the neighbours come with it because they
  # are the same one-liner and a list that stops at the first caller is
  # the shape that drifts.
  #
  # `forty_two` is deliberately NOT here: it is a joke method, and a
  # reader who meets it in this file should find it in Rails' docs
  # rather than in ours.
  def second
    self[1]
  end

  def third
    self[2]
  end

  def fourth
    self[3]
  end

  def fifth
    self[4]
  end

  # AS `without` / `excluding` (core_ext/enumerable.rb): the receiver
  # minus the named elements. `Relation` already answers both (they are
  # what `Room.opens.without(current)` needs); an Array did not, and a
  # test body holding a materialized association is exactly where the
  # Array form turns up — campfire's `rooms/refreshes_controller_test`
  # writes `@room.messages.without(@old_message)`.
  #
  # Rails compares with `==`; two loads of the same row are different
  # objects here, so this is IDENTITY on a model unless the model
  # defines `==`. Recorded rather than worked around: `Base` documents
  # why it defines no equality protocol.
  def without(*values)
    reject { |x| values.include?(x) }
  end

  alias_method :excluding, :without
end

# Not over ActiveSupport itself where a framework test loads it beside this file: its `with_options` is the one.
unless Object.method_defined?(:with_options)
  class Object
    def with_options(options, &block)
      merger = ActiveSupport::OptionMerger.new(self, options)
      return merger unless block
      block.arity.zero? ? merger.instance_eval(&block) : block.call(merger)
    end
  end

  module ActiveSupport
    # Not a BasicObject: ActiveSupport's own is an Object, and a framework test that loads it after this file reopens it.
    class OptionMerger
      instance_methods.each do |method|
        undef_method(method) unless method.start_with?("__", "instance_eval", "class", "object_id")
      end

      def initialize(context, options)
        @context = context
        @options = options
      end

      private

      def method_missing(method, *arguments, &block)
        options = arguments.last.respond_to?(:to_hash) ? deep_merge(@options, arguments.pop.to_hash) : @options
        @context.__send__(method, *arguments, **options, &block)
      end

      # Rails' `Hash#deep_merge`, which this runtime does not reopen Hash with.
      def deep_merge(base, other)
        base.merge(other) { |_, mine, theirs| mine.is_a?(::Hash) && theirs.is_a?(::Hash) ? deep_merge(mine, theirs) : theirs }
      end

      def respond_to_missing?(*arguments)
        @context.respond_to?(*arguments)
      end
    end
  end
end

# Not for the app's own calls, which the lowering grounds: a gem's file runs this as it loads (Devise's csrf_cleaner).
# Not over ActiveSupport itself where a framework test loads it beside this file: its `try` is the one.
unless Object.method_defined?(:try)
  class Object
    def try(*args, &block)
      if args.empty? && block
        block.arity.zero? ? instance_eval(&block) : yield(self)
      elsif !args.empty? && respond_to?(args.first)
        public_send(*args, &block)
      end
    end

    def try!(*args, &block)
      if args.empty? && block
        block.arity.zero? ? instance_eval(&block) : yield(self)
      else
        public_send(*args, &block)
      end
    end
  end

  class NilClass
    def try(*)
      nil
    end

    def try!(*)
      nil
    end
  end
end

# ActiveSupport's `Class#class_attribute` (core_ext/class/attribute.rb), for a call the class body does not write
# itself, which the ingest lowers: a gem's `self.extended(base)` hook's `base.class_attribute :mappings`.
unless Class.method_defined?(:class_attribute)
  class Class
    def class_attribute(*attrs, instance_accessor: true, instance_reader: instance_accessor, instance_writer: instance_accessor, instance_predicate: true, default: nil)
      attrs.each do |name|
        ivar = :"@#{name}"
        singleton_class.send(:redefine_class_attribute, name, default)
        singleton_class.define_method(:"#{name}=") do |value|
          singleton_class.send(:redefine_class_attribute, name, value)
          value
        end
        singleton_class.define_method(:"#{name}?") { !!public_send(name) } if instance_predicate
        if instance_reader
          define_method(name) { instance_variable_defined?(ivar) ? instance_variable_get(ivar) : self.class.public_send(name) }
          define_method(:"#{name}?") { !!public_send(name) } if instance_predicate
        end
        define_method(:"#{name}=") { |value| instance_variable_set(ivar, value) } if instance_writer
      end
    end
  end

  class Module
    private

    # Not `define_method` over the old one: Ruby warns of each redefinition under -w, as Rails silences it.
    def redefine_class_attribute(name, value)
      remove_method(name) if method_defined?(name, false) || private_method_defined?(name, false)
      define_method(name) { value }
    end
  end
end

# ActiveSupport's String inflections and Hash/Array extensions, for a receiver the analysis did not type, which the
# lowering would otherwise rewrite to the typed runtime's (`ActiveSupport.camelize(s)`): a gem's own code, such as
# simple_form's `options.reverse_merge!(…)`. Each only where ActiveSupport itself has not defined it.
class String
  unless method_defined?(:camelize)
    def camelize(first_letter = :upper)
      s = sub(/^[a-z\d]*/) { |m| first_letter == :lower ? m : m.capitalize }
      s.gsub(%r{(?:_|(/))([a-z\d]*)}i) { "#{$1}#{$2.capitalize}" }.gsub("/", "::")
    end
  end

  unless method_defined?(:underscore)
    def underscore
      return dup unless match?(/[A-Z-]|::/)
      gsub("::", "/").gsub(/([A-Z\d]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').tr("-", "_").downcase
    end
  end

  unless method_defined?(:humanize)
    def humanize(capitalize: true, keep_id_suffix: false)
      s = tr("_", " ").lstrip
      s = s.delete_suffix(" id") unless keep_id_suffix
      s = s.downcase
      capitalize ? s.sub(/\A\w/) { |m| m.upcase } : s
    end
  end

  unless method_defined?(:dasherize)
    def dasherize
      tr("_", "-")
    end
  end

  unless method_defined?(:demodulize)
    def demodulize
      (i = rindex("::")) ? self[(i + 2)..] : dup
    end
  end

  unless method_defined?(:constantize)
    def constantize
      Object.const_get(self)
    end
  end
end

class Hash
  unless method_defined?(:reverse_merge)
    def reverse_merge(other_hash)
      other_hash.merge(self)
    end

    def reverse_merge!(other_hash)
      replace(reverse_merge(other_hash))
    end
    alias_method :with_defaults, :reverse_merge
    alias_method :with_defaults!, :reverse_merge!
  end

  unless method_defined?(:deep_merge)
    def deep_merge(other_hash, &block)
      dup.deep_merge!(other_hash, &block)
    end

    def deep_merge!(other_hash, &block)
      merge!(other_hash) do |key, this_val, other_val|
        if this_val.is_a?(Hash) && other_val.is_a?(Hash)
          this_val.deep_merge(other_val, &block)
        elsif block
          block.call(key, this_val, other_val)
        else
          other_val
        end
      end
    end
  end

  unless method_defined?(:stringify_keys)
    def stringify_keys
      transform_keys(&:to_s)
    end

    def symbolize_keys
      transform_keys { |key| key.to_sym rescue key }
    end
  end

  unless method_defined?(:extractable_options?)
    def extractable_options?
      instance_of?(Hash)
    end
  end
end

class Array
  unless method_defined?(:extract_options!)
    def extract_options!
      last.is_a?(Hash) && last.extractable_options? ? pop : {}
    end
  end

  # When an app helper or test passes an already-materialized Array into a
  # method expecting a Relation that calls `find_each`, iterate cleanly.
  unless method_defined?(:find_each)
    def find_each(start: nil, finish: nil, batch_size: 1000, error_on_ignore: nil, order: :asc, &block)
      return enum_for(:find_each, start: start, finish: finish, batch_size: batch_size, error_on_ignore: error_on_ignore, order: order) unless block_given?
      each(&block)
    end
  end
end

# ActiveSupport's Numeric byte-size helpers (core_ext/numeric/bytes.rb):
# `5.megabytes`, `1.megabyte`, `512.kilobytes`, etc.
class Numeric
  unless method_defined?(:bytes)
    def bytes = self
    alias_method :byte, :bytes
    def kilobytes = self * 1024
    alias_method :kilobyte, :kilobytes
    def megabytes = self * 1024**2
    alias_method :megabyte, :megabytes
    def gigabytes = self * 1024**3
    alias_method :gigabyte, :gigabytes
    def terabytes = self * 1024**4
    alias_method :terabyte, :terabytes
    def petabytes = self * 1024**5
    alias_method :petabyte, :petabytes
    def exabytes = self * 1024**6
    alias_method :exabyte, :exabytes
    def zettabytes = self * 1024**7
    alias_method :zettabyte, :zettabytes
  end
end

# ActiveSupport's `HashWithIndifferentAccess`: String keys, read and written by a Symbol as well, nested Hashes
# converted, for a gem's code on untyped values (Doorkeeper's `request.parameters.values_at(:client_id, …)`).
unless defined?(ActiveSupport::HashWithIndifferentAccess)
  module ActiveSupport
    class HashWithIndifferentAccess < Hash
      # Rails' constructor: a Hash's entries and its defaults, or a plain default value.
      def initialize(constructor = nil)
        if constructor.respond_to?(:to_hash)
          super()
          update(constructor)
          hash = constructor.is_a?(Hash) ? constructor : constructor.to_hash
          self.default = hash.default unless hash.default.nil?
          self.default_proc = hash.default_proc if hash.default_proc
        elsif constructor.nil?
          super()
        else
          super(constructor)
        end
      end

      # Rails' `extractable_options?`: an indifferent Hash is a trailing options Hash too.
      def extractable_options?
        true
      end

      def self.[](*args)
        new.merge!(Hash[*args])
      end

      alias regular_writer []=
      private :regular_writer

      def []=(key, value)
        super(convert_key(key), convert_value(value, true))
      end
      alias store []=

      def [](key)
        super(convert_key(key))
      end

      def fetch(key, *extras, &block)
        super(convert_key(key), *extras, &block)
      end

      def dig(key, *rest)
        super(convert_key(key), *rest)
      end

      def key?(key)
        super(convert_key(key))
      end
      alias include? key?
      alias has_key? key?
      alias member? key?

      # Not left to Hash's: MRI's `fetch_values` looks keys up in C, past this class's `fetch`.
      def fetch_values(*keys, &block)
        keys.map { |key| fetch(key, &block) }
      end

      def values_at(*keys)
        keys.map { |key| self[key] }
      end

      def delete(key)
        super(convert_key(key))
      end

      # Rails' `update`: a key already here takes the block's answer for its old and new values.
      def update(*others, &block)
        others.each do |other|
          # Not `to_hash` for another indifferent Hash: that rebuilds its nested ones, and a copy is shallow in Rails.
          indifferent = other.is_a?(HashWithIndifferentAccess)
          (indifferent ? other : other.to_hash).each_pair do |key, value|
            value = block.call(convert_key(key), self[key], value) if block && key?(key)
            # Not converted again from another indifferent Hash: its values are already, and a copy shares them.
            regular_writer(convert_key(key), indifferent ? value : convert_value(value))
          end
        end
        self
      end
      alias merge! update

      def merge(*others, &block)
        dup.update(*others, &block)
      end

      # Rails' `reverse_merge`: the defaults' keys converted first, so this Hash's own values win under either spelling.
      def reverse_merge(other_hash)
        self.class.new(other_hash).merge!(self)
      end
      alias with_defaults reverse_merge

      def reverse_merge!(other_hash)
        replace(reverse_merge(other_hash))
      end
      alias with_defaults! reverse_merge!

      def replace(other_hash)
        super(self.class.new(other_hash))
      end

      # Rails' filters and transforms: an indifferent Hash again, its keys written through `[]=`.
      def select(*args, &block)
        return to_enum(:select) unless block
        dup.tap { |hash| hash.select!(*args, &block) }
      end
      alias filter select

      def reject(*args, &block)
        return to_enum(:reject) unless block
        dup.tap { |hash| hash.reject!(*args, &block) }
      end

      def transform_values(&block)
        return to_enum(:transform_values) unless block
        dup.tap { |hash| hash.transform_values!(&block) }
      end

      # Rails 8.1's: the whole Hash transformed first and then taken in, so keys that trade places keep their values.
      def transform_keys(mapping = nil, &block)
        return to_enum(:transform_keys) if mapping.nil? && !block
        self.class.new(mapping ? super(mapping, &block) : super(&block))
      end

      def transform_keys!(mapping = nil, &block)
        return to_enum(:transform_keys!) if mapping.nil? && !block
        transformed = transform_keys(mapping, &block)
        transformed.default = default
        transformed.default_proc = default_proc if default_proc
        replace(transformed)
        self
      end

      # Rails' `symbolize_keys`: a plain Hash, since an indifferent one would write the Symbols back as Strings.
      def symbolize_keys
        to_hash.transform_keys { |key| key.respond_to?(:to_sym) ? key.to_sym : key }
      end
      alias to_options symbolize_keys

      def compact
        dup.tap(&:compact!)
      end

      def slice(*keys)
        self.class.new(super(*keys.map { |key| convert_key(key) }))
      end

      def except(*keys)
        self.class.new(super(*keys.map { |key| convert_key(key) }))
      end

      def dup
        self.class.new(self)
      end

      def with_indifferent_access
        dup
      end

      def to_hash
        out = {}
        out.default = default
        out.default_proc = default_proc if default_proc
        each { |key, value| out[key] = plain(value) }
        out
      end

      private

      # Rails' `to_hash` conversion: nested indifferent Hashes, in Arrays too, become plain ones.
      def plain(value)
        case value
        when HashWithIndifferentAccess then value.to_hash
        when Array then value.map { |item| plain(item) }
        else value
        end
      end

      def convert_key(key)
        key.is_a?(Symbol) ? key.name : key
      end

      # Not map!: Spinel rebuilt the Array a map! answering untyped values wrote, and Rails' []= keeps the caller's.
      def convert_value(value, assignment = false)
        case value
        when HashWithIndifferentAccess then value
        when Hash then self.class.new(value)
        when Array
          return value.map { |item| convert_value(item) } unless assignment && !value.frozen?
          value.each_index { |i| value[i] = convert_value(value[i], true) }
          value
        else value
        end
      end
    end
  end

  class Hash
    def with_indifferent_access
      ActiveSupport::HashWithIndifferentAccess.new(self)
    end
  end
end

# ActiveSupport's Module#module_parent_name / module_parent / module_parents, as Rails 8.1 defines them (a gem's own
# lookup up its namespaces: view_component's `module_parents` for the config it inherits).
class Module
  unless method_defined?(:module_parents)
    def module_parent_name
      return @parent_name if defined?(@parent_name)
      return nil if name.nil?
      parent_name = name =~ /::[^:]+\z/ ? -$` : nil
      @parent_name = parent_name unless frozen?
      parent_name
    end

    def module_parent
      module_parent_name ? Object.const_get(module_parent_name) : Object
    end

    def module_parents
      parents = []
      if module_parent_name
        parts = module_parent_name.split("::")
        until parts.empty?
          parents << Object.const_get(parts * "::")
          parts.pop
        end
      end
      parents << Object unless parents.include?(Object)
      parents
    end
  end
end

# ActiveSupport's Class#descendants (Rails 8.1 `core_ext/class/subclasses.rb`): view_component's eager compile walks
# `ViewComponent::Base.descendants` when the app eager loads.
class Class
  unless method_defined?(:descendants)
    def descendants
      subclasses.concat(subclasses.flat_map(&:descendants))
    end
  end
end

# ActiveSupport's `ERB::Util.json_escape` (core_ext/erb/util.rb), which the stdlib ERB the boot requires does not
# define. The Spinel tree's is in erb_spinel.rb.
# Not over ActiveSupport itself where a framework test loads it beside this file: its `json_escape` is the one.
# `require "erb"` as Rails' file has it: a process that loads this file without the boot has no ERB yet.
require "erb"
unless ERB::Util.respond_to?(:json_escape)
  module ERB::Util
    def self.json_escape(s)
      ActiveSupport.json_escape(s.to_s)
    end
  end
end

# On CRuby, JSON request bodies and multipart uploads carry native booleans,
# numbers, and ActionDispatch::Http::UploadedFile objects alongside Strings.
# Keep those permitted scalars intact through `provided`, `str`, `scalar`,
# `permitted`, and `scalar_list` (converting non-file scalars to String where
# typed *Params factories expect Strings, and preserving UploadedFile objects
# without `.to_s`-ing them), while keeping multiparameter parts strictly String
# so unsupported non-String parts stay rejected.
module Params
  class << self
    if method_defined?(:multiparameter_cast)
      alias_method :__rh_multiparameter_cast, :multiparameter_cast

      def multiparameter_cast(sub, key)
        names = Params.multiparameter_names(sub, key)
        return "" if names.any? { |name| !sub.fetch(name, nil).is_a?(String) }
        __rh_multiparameter_cast(sub, key)
      end
    end

    def provided(sub, key)
      return false unless sub.key?(key)
      value = sub.fetch(key, nil)
      !value.nil? && !value.is_a?(Hash) && !value.is_a?(Array)
    end

    def str(sub, key, fallback)
      return fallback unless sub.key?(key)
      value = sub.fetch(key, nil)
      return fallback if value.nil? || value.is_a?(Hash) || value.is_a?(Array)
      value.is_a?(String) ? value + "" : value.to_s
    end

    def scalar(sub, key)
      cast = Params.multiparameter_cast(sub, key)
      return cast if cast != ""
      return "" unless sub.key?(key)
      value = sub.fetch(key, nil)
      return "" if value.nil? || value.is_a?(Hash) || value.is_a?(Array)
      return value if value.respond_to?(:original_filename)
      value.is_a?(String) ? value + "" : value.to_s
    end

    def permitted(acc, params, key, name)
      acc[name] = Params.scalar(params, key) if Params.provided(params, key)
      acc
    end

    def scalar_list(sub, key)
      out = []
      return out unless Params.scalar_list_provided(sub, key)
      value = sub.fetch(key, nil)
      if value.is_a?(Array)
        value.each do |item|
          if item.nil?
            out.push("")
          elsif item.respond_to?(:original_filename)
            out.push(item)
          else
            out.push(item.to_s)
          end
        end
      end
      out
    end
  end
end

require "digest"
module ActiveSupport
  unless defined?(ActiveSupport::Digest)
    # Rails' `ActiveSupport::Digest` (activesupport/lib/active_support/digest.rb):
    # short 32-hex-char SHA-256 digest used for cache keys and view digests.
    module Digest
      class << self
        attr_writer :hash_digest_class

        def hash_digest_class
          @hash_digest_class ||= ::Digest::SHA256
        end

        def hexdigest(arg)
          hash_digest_class.hexdigest(arg.to_s)[0, 32]
        end

        def hexdigest_from_digest(digest)
          digest.hexdigest[0, 32]
        end
      end
    end
  end
end

# CRuby controller instrumentation for `process_action.action_controller`:
# populates Rails 8.1's `db_runtime`, `queries_count`, `view_runtime` (only
# when a view rendered), `status` / `exception`, `Event#cpu_time` and
# `Event#gc_time`, and calls `controller.send(:append_info_to_payload, payload)`.
if defined?(ActiveSupport::Notifications)
  module ActiveSupport
    module Notifications
      SqlBind = Struct.new(:name, :value) unless const_defined?(:SqlBind, false)

      def self.sql_binds_for(sql)
        return [] unless sql.is_a?(String)
        return [] unless sql.include?("=") || sql.include?("(")
        stripped = sql.include?("'") ? sql.gsub(/'(?:''|[^'])*'/, "''") : sql
        binds = []
        stripped.scan(/\bIN\s*\(\s*(-?\d+(?:\s*,\s*-?\d+)*)\s*\)|=\s*(-?\d+)\b/i) do |in_list, eq_val|
          if in_list
            in_list.split(",").each { |n| binds << SqlBind.new(nil, n.strip.to_i) }
          elsif eq_val
            binds << SqlBind.new(nil, eq_val.to_i)
          end
        end
        binds
      end

      class Subscriber
        def notify(name, start, finish, wall, payload)
          if name == "sql.active_record" && payload.is_a?(Hash) && !payload.key?(:binds)
            payload[:binds] = ActiveSupport::Notifications.sql_binds_for(payload[:sql])
          end
          if @monotonic
            @listener.call(name, start, finish, nil, payload)
          elsif @listener.arity == 1
            cpu_ms = Thread.current[:active_support_event_cpu_ms] || 0.0
            gc_ms = Thread.current[:active_support_event_gc_ms] || 0.0
            @listener.call(Event.new(name, Time.at(wall + start), Time.at(wall + finish), nil, payload, finish - start, cpu_ms, gc_ms))
          else
            @listener.call(name, Time.at(wall + start), Time.at(wall + finish), nil, payload)
          end
          nil
        end
      end

      def self.sql(statement)
        return nil unless @process_listening || @sql_listening || listening?("sql.active_record")
        return nil if Thread.current[:active_support_publishing_sql] == true
        stack = Thread.current[:active_support_process_stack]
        frame = stack && !stack.empty? ? stack.last : nil
        frame[:queries] += 1 if frame
        if @sql_listening || listening?("sql.active_record")
          Thread.current[:active_support_publishing_sql] = true
          begin
            start = monotonic_now
            finish = monotonic_now
            frame[:db_ms] += (finish - start) * 1000.0 if frame
            publish("sql.active_record", start, finish, { sql: statement, name: "SQL" })
          ensure
            Thread.current[:active_support_publishing_sql] = false
          end
        end
        nil
      end

      def self.render_start
        return 0.0 unless @render_listening || @process_listening
        depth = Thread.current[:active_support_render_depth]
        Thread.current[:active_support_render_depth] = (depth.nil? ? 0 : depth) + 1
        monotonic_now
      end

      def self.render_finish(name, identifier, started)
        return nil if started == 0.0
        depth = Thread.current[:active_support_render_depth]
        depth = depth.nil? ? 1 : depth
        Thread.current[:active_support_render_depth] = depth - 1
        finish = monotonic_now
        if depth == 1 && @process_listening
          stack = Thread.current[:active_support_process_stack]
          if stack && !stack.empty?
            frame = stack.last
            frame[:view_ms] += (finish - started) * 1000.0
            frame[:rendered_view] = true
          end
        end
        return nil unless @render_listening
        items = Thread.current[:active_support_render_collection_depths]
        if !items.nil? && !items.empty? && items[items.length - 1] == depth
          counts = Thread.current[:active_support_render_collection_counts]
          counts[counts.length - 1] = counts[counts.length - 1] + 1
          return nil
        end
        publish(name, started, finish, { identifier: identifier })
      end

      def self.start_processing(controller, action, route_pattern = "")
        Thread.current[:active_support_render_depth] = 0
        return 0.0 unless @process_listening
        cpu_start = begin
          Process.clock_gettime(Process::CLOCK_THREAD_CPUTIME_ID, :float_millisecond)
        rescue StandardError
          0.0
        end
        gc_start = GC.respond_to?(:total_time) ? (GC.total_time / 1_000_000.0) : 0.0
        stack = (Thread.current[:active_support_process_stack] ||= [])
        stack.push({ db_ms: 0.0, queries: 0, view_ms: 0.0, rendered_view: false, cpu_start: cpu_start, gc_start: gc_start })
        now = monotonic_now
        payload = route_pattern.empty? ? { controller: controller, action: action } : { controller: controller, action: action, route_pattern: route_pattern }
        publish("start_processing.action_controller", now, now, payload)
        now
      end

      class Event
        def initialize(name, start, ending, transaction_id, payload, span = nil, cpu_time = 0.0, gc_time = 0.0)
          @name = name
          @time = start
          @end = ending
          @transaction_id = transaction_id
          @payload = payload
          @span = if !span.nil?
            span.to_f
          elsif !start.nil? && !ending.nil? && ending.respond_to?(:-)
            (ending - start).to_f
          else
            0.0
          end
          @cpu_time = cpu_time
          @gc_time = gc_time
        end
      end

      EXCEPTION_STATUS_CODES = {
        "ActiveRecord::RecordNotFound" => 404,
        "ActionController::RoutingError" => 404,
        "AbstractController::ActionNotFound" => 404,
        "ActionController::ParameterMissing" => 400,
        "ActionController::BadRequest" => 400,
        "ActionController::UnknownFormat" => 406,
        "ActionController::MissingExactTemplate" => 406,
        "ActiveRecord::RecordInvalid" => 422,
        "ActiveRecord::RecordNotSaved" => 422,
        "ActionController::InvalidAuthenticityToken" => 422,
        "ActionController::InvalidCrossOriginRequest" => 422,
        "ActiveRecord::StaleObjectError" => 409
      }.freeze

      def self.process_action(controller, action, started, controller_obj = nil, exception = nil)
        return nil if started == 0.0
        stack = Thread.current[:active_support_process_stack]
        frame = stack && !stack.empty? ? stack.pop : nil
        finish = monotonic_now
        cpu_ms = if frame
          now_cpu = begin
            Process.clock_gettime(Process::CLOCK_THREAD_CPUTIME_ID, :float_millisecond)
          rescue StandardError
            frame[:cpu_start]
          end
          d = now_cpu - frame[:cpu_start]
          d > 0.0 ? d : 0.0
        else
          0.0
        end
        gc_ms = if frame && GC.respond_to?(:total_time)
          d = (GC.total_time / 1_000_000.0) - frame[:gc_start]
          d > 0.0 ? d : 0.0
        else
          0.0
        end
        payload = {
          controller: controller,
          action: action,
          db_runtime: frame ? frame[:db_ms] : 0.0,
          queries_count: frame ? frame[:queries] : 0
        }
        payload[:view_runtime] = frame[:view_ms] if frame && frame[:rendered_view]
        if exception
          payload[:exception] = [exception.class.name, exception.message]
          payload[:exception_object] = exception
          mapped = EXCEPTION_STATUS_CODES[exception.class.name]
          payload[:status] = mapped if mapped
        elsif !controller_obj.nil?
          payload[:status] = controller_obj.status
        end
        if !controller_obj.nil? && controller_obj.respond_to?(:append_info_to_payload, true)
          controller_obj.send(:append_info_to_payload, payload)
        end
        prev_cpu = Thread.current[:active_support_event_cpu_ms]
        prev_gc = Thread.current[:active_support_event_gc_ms]
        Thread.current[:active_support_event_cpu_ms] = cpu_ms
        Thread.current[:active_support_event_gc_ms] = gc_ms
        begin
          publish("process_action.action_controller", started, finish, payload)
        ensure
          Thread.current[:active_support_event_cpu_ms] = prev_cpu
          Thread.current[:active_support_event_gc_ms] = prev_gc
        end
      end
    end
  end
end

# Rails' `ActionText::Content#attachables`: resolve each `<action-text-attachment>`
# node back to its attachable record in document order, batching `ActiveStorage::Blob`
# lookups into a single query.
if defined?(ActionText::Content)
  module ActionText
    class Content
      def attachables
        nodes = attachments
        return [] if nodes.empty?

        pre_resolved = []
        blob_ids = []
        nodes.each do |att|
          built = ActionText::Content.content_type_attachable(att)
          if !built.nil?
            pre_resolved << built
          else
            pre_resolved << nil
            if att.resolved_model_name == "ActiveStorage::Blob"
              id = att.resolved_id
              blob_ids << id if id && id != 0
            end
          end
        end
        blob_ids.uniq!

        blobs_by_id = if !blob_ids.empty? && defined?(ActiveStorage::Blob)
          sql = "SELECT #{ActiveStorage::Blob.columns("b")} FROM active_storage_blobs b WHERE b.id IN (#{blob_ids.map(&:to_i).join(",")})"
          ActiveRecord.adapter.select_rows(sql).each_with_object({}) do |row, h|
            blob = ActiveStorage::Blob.from_row(row)
            h[blob.id] = blob
          end
        else
          {}
        end

        out = []
        nodes.each_with_index do |att, idx|
          rec = pre_resolved[idx]
          if rec.nil?
            model_name = att.resolved_model_name
            rec = if model_name == "ActiveStorage::Blob"
              blobs_by_id[att.resolved_id] || ActionText::Attachables::MissingAttachable.new(att["sgid"])
            else
              att.attachable
            end
          end
          out << rec unless rec.nil?
        end
        out
      end
    end
  end
end

module ActiveSupport
  # Rails' `ActiveSupport::CurrentAttributes.reset_all`: reset every
  # thread-local CurrentAttributes instance (stored by `ingest::current_attributes`
  # under `:__current_attrs_*`) after each request and around each test.
  def self.reset_current_attributes!
    thread = Thread.current
    thread.keys.each do |key|
      next unless key.to_s.start_with?("__current_attrs_")
      instance = thread[key]
      if instance.respond_to?(:reset)
        instance.reset
      else
        thread[key] = nil
      end
    end
    nil
  end
end
