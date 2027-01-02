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
    # A record answers for itself: `ActiveRecord::Core` declares `blank?`
    # and `present?`, so in Rails a record never arrives here and its
    # `empty?` is never asked. The emitted record declares neither, so the
    # question is asked here instead, before the generic form — of the
    # class, since `is_a?` is a method an app may answer as it likes.
    return false if defined?(::ActiveRecord::Base) && ::ActiveRecord::Base === self

    respond_to?(:empty?) ? !!empty? : !self
  end

  def present?
    # `ActiveRecord::Core` declares `present?` as its own `true`, not as
    # the opposite of `blank?`, so a model that answers `blank?` itself —
    # a null object's, say — is still present in Rails. Asked of the
    # class, as `blank?` above asks.
    return true if defined?(::ActiveRecord::Base) && ::ActiveRecord::Base === self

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
    duplicable? ? dup : self
  end

  # ActiveSupport's `Object#in?` (core_ext/object/inclusion.rb).
  unless method_defined?(:in?)
    def in?(another_object)
      another_object.is_a?(Range) ? another_object.cover?(self) : another_object.include?(self)
    rescue NoMethodError
      raise ArgumentError.new("The parameter passed to #in? must respond to #include?")
    end
  end
end

class Array
  unless respond_to?(:wrap)
    def self.wrap(object)
      if object.nil?
        []
      elsif object.respond_to?(:to_ary)
        object.to_ary || [object]
      else
        [object]
      end
    end
  end
end

class Numeric
  unless method_defined?(:to_fs)
    def to_fs(format = :default, options = {})
      helper = ActiveSupport::NumberHelper
      case format
      when :delimited then helper.number_to_delimited(self, options)
      when :rounded then helper.number_to_rounded(self, options)
      when :percentage then helper.number_to_percentage(self, options)
      when :currency then helper.number_to_currency(self, options)
      when :phone then helper.number_to_phone(self, options)
      when :human then helper.number_to_human(self, options)
      when :human_size then helper.number_to_human_size(self, options)
      else
        to_s
      end
    end
  end
end

if defined?(Rails)
  module Rails
    unless respond_to?(:logger=)
      def self.logger=(value)
        @logger = value
      end
    end

    if defined?(Rails::AppPath)
      class AppPath
        unless method_defined?(:each_filename)
          def each_filename(&block)
            return enum_for(:each_filename) unless block_given?
            to_s.split("/").reject(&:empty?).each(&block)
            nil
          end
        end
      end
    end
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

  # ActiveSupport `Hash#except!` (core_ext/hash/except.rb): deletes the given
  # keys in place and returns self.
  def except!(*keys)
    keys.each { |k| delete(k) }
    self
  end unless method_defined?(:except!)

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
  def initialize(value = "")
    super(value)
    @html_safe = true
  end

  def html_safe?
    @html_safe
  end

  def html_safe
    return self if @html_safe
    return dup.html_safe if frozen?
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

  # ActionView::OutputBuffer / ViewComponent compatibility: temporarily swap
  # buffer contents while yielding, returning what was accumulated and
  # restoring the prior contents in `ensure`.
  def with_buffer(buf = nil)
    new_buf = buf.nil? ? +"" : buf.to_s
    old = dup
    old_safe = @html_safe
    String.instance_method(:replace).bind_call(self, new_buf)
    @html_safe = true
    begin
      yield
      dup
    ensure
      String.instance_method(:replace).bind_call(self, old)
      @html_safe = old_safe
    end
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

  # Rails' `SafeBuffer#%`: what a safe format is given is escaped, a Hash's values and an Array's elements.
  def %(args)
    return super unless html_safe?
    escaped =
      case args
      when Hash then args.transform_values { |value| format_arg(value) }
      else Array(args).map { |value| format_arg(value) }
      end
    SafeString.new(super(escaped))
  end

  # Rails' `SafeBuffer#*`.
  def *(_)
    html_safe? ? SafeString.new(super) : super
  end

  private

  # Not a number: `%d` and `%.2f` take one, and it holds nothing to escape.
  def format_arg(value) = value.is_a?(Numeric) ? value : ActionView::ViewHelpers.html_escape(value)

  def set_block_back_references(block, match_data)
    block.binding.eval("proc { |m| $~ = m }").call(match_data)
  rescue ArgumentError
    # C-level Proc has no Ruby binding.
  end
end

module ActiveSupport
  SafeBuffer = ::SafeString unless const_defined?(:SafeBuffer, false)
end

class String
  # Not only rewritten at emit: a receiver a gem hands the app is untyped (lobsters' rack-attack `request.path.starts_with?`).
  alias_method :starts_with?, :start_with? unless method_defined?(:starts_with?)
  alias_method :ends_with?, :end_with? unless method_defined?(:ends_with?)

  unless method_defined?(:first)
    def first(limit = 1)
      if limit == 0
        ""
      elsif limit >= length
        dup
      elsif limit > 0
        self[0, limit]
      else
        raise ArgumentError, "negative limit"
      end
    end
  end

  unless method_defined?(:last)
    def last(limit = 1)
      if limit == 0
        ""
      elsif limit >= length
        dup
      elsif limit > 0
        self[-limit, limit]
      else
        raise ArgumentError, "negative limit"
      end
    end
  end

  # AS specializes String#blank? to treat whitespace-only as blank.
  # Fast-path non-empty ASCII-compatible strings whose first byte is printable
  # ASCII (33..126), bypassing the regexp engine on the common non-blank case.
  def blank?
    return true if empty?
    enc = encoding
    if enc == Encoding::UTF_8 || enc == Encoding::US_ASCII || enc == Encoding::ASCII_8BIT
      b = getbyte(0)
      return false if b >= 33 && b <= 126 && valid_encoding?
    end
    match?(/\A[[:space:]]*\z/)
  rescue Encoding::CompatibilityError
    # A UTF-16 or UTF-32 String takes no ASCII pattern.
    match?(Regexp.new("\\A[[:space:]]*\\z".encode(encoding), Regexp::FIXEDENCODING))
  end

  # Rails' non-destructive form returns a squished copy (and marks a SafeString unsafe).
  def squish
    dup.squish!
  end

  # Lead bytes of every non-ASCII UTF-8 Unicode `[[:space:]]` code point
  # (U+0085/U+00A0 => 0xC2, U+1680 => 0xE1, U+2000..U+205F => 0xE2, U+3000 => 0xE3).
  RH_NON_ASCII_SPACE_LEAD_RE = /[\xC2\xE1\xE2\xE3]/n.freeze

  # Rails' destructive form returns the receiver even when unchanged.
  # Pure-C `tr!`/`squeeze!`/`strip!` fast path for ASCII strings and valid UTF-8
  # strings containing no non-ASCII whitespace lead bytes (UTF-8 multi-byte
  # sequences are strictly >= 0x80 and cannot collide with ASCII whitespace).
  def squish!
    if ascii_only?
      tr!("\t\n\r\f\v", " ")
      squeeze!(" ")
      strip!
      return self
    end
    if encoding == Encoding::UTF_8 && valid_encoding?
      force_encoding(Encoding::ASCII_8BIT)
      begin
        unless RH_NON_ASCII_SPACE_LEAD_RE.match?(self)
          tr!("\t\n\r\f\v", " ")
          squeeze!(" ")
          strip!
          return self
        end
      ensure
        force_encoding(Encoding::UTF_8)
      end
    end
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
    ActiveSupport::Inflector.singularize(self)
  end

  # AS `String#first(limit = 1)` / `String#last(limit = 1)` (core_ext/string/access.rb)
  # so Ruby-family targets can leave `.first` / `.last` as native dispatch without
  # mis-rewriting dynamic/JSON Array values whose inferred type fell back to String.
  def first(limit = 1)
    ActiveSupport.string_first(self, limit)
  end

  def last(limit = 1)
    ActiveSupport.string_last(self, limit)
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

  # AS `parameterize`: transliterate accented Latin characters, downcase (unless
  # `preserve_case: true`), squash non-alphanumerics to the separator, collapse
  # runs, and trim edges. Keeps the zero-transliteration ASCII fast path.
  def parameterize(separator: "-", preserve_case: false)
    base = ascii_only? ? self : ActiveSupport::Inflector.transliterate(self)
    base = base.downcase unless preserve_case
    pattern = preserve_case ? /[^a-zA-Z0-9\-_]+/ : /[^a-z0-9\-_]+/
    return base.gsub(pattern, "") if separator.nil? || separator.empty?
    if separator == "-"
      return base
        .gsub(pattern, "-")
        .gsub(/-{2,}/, "-")
        .gsub(/\A-|-\z/, "")
    end
    sep_re = Regexp.escape(separator)
    base
      .gsub(pattern, separator)
      .gsub(/#{sep_re}{2,}/, separator)
      .gsub(/\A#{sep_re}|#{sep_re}\z/, "")
  end
end

module ActiveSupport
  # Delegate compiler-lowered `ActiveSupport.parameterize(str)` to CRuby's
  # transliterating `String#parameterize` so accented Latin characters
  # ("Cópia" -> "copia") match Rails' `ActiveSupport::Inflector.parameterize`.
  def self.parameterize(str, separator: "-", preserve_case: false)
    str.to_s.parameterize(separator: separator, preserve_case: preserve_case)
  end
end

class String

  # ActiveSupport's `String#first`, `last`, `from`, `to` (core_ext/string/access.rb).
  unless method_defined?(:first)
    def first(limit = 1)
      if limit == 0
        ""
      elsif limit >= size
        dup
      elsif limit < 0
        raise ArgumentError, "negative limit"
      else
        slice(0, limit)
      end
    end
  end

  unless method_defined?(:last)
    def last(limit = 1)
      if limit == 0
        ""
      elsif limit >= size
        dup
      elsif limit < 0
        raise ArgumentError, "negative limit"
      else
        slice(-limit, limit)
      end
    end
  end

  unless method_defined?(:from)
    def from(position)
      self[position..-1]
    end
  end

  unless method_defined?(:to)
    def to(position)
      self[0..position]
    end
  end
end

# ActiveSupport's `Enumerable#index_by` and `Enumerable#index_with`
# (core_ext/enumerable.rb).
module Enumerable
  unless method_defined?(:index_by)
    def index_by
      return to_enum(:index_by) { size if respond_to?(:size) } unless block_given?
      result = {}
      each { |elem| result[yield(elem)] = elem }
      result
    end
  end

  unless method_defined?(:index_with)
    INDEX_WITH_DEFAULT = Object.new.freeze

    def index_with(default = INDEX_WITH_DEFAULT)
      if block_given?
        result = {}
        each { |elem| result[elem] = yield(elem) }
        result
      elsif !INDEX_WITH_DEFAULT.equal?(default)
        result = {}
        each { |elem| result[elem] = default }
        result
      else
        to_enum(:index_with) { size if respond_to?(:size) }
      end
    end
  end
end

class Array
  # AS `to_sentence` with its three connector options and I18n `support.array.*`
  # lookup (falling back to :en defaults: "a", "a and b", "a, b, and c").
  def to_sentence(options = {})
    options.assert_valid_keys(:words_connector, :two_words_connector, :last_word_connector, :locale)
    locale = options[:locale]
    i18n_conn = lambda do |key, fallback|
      if defined?(::I18n) && ::I18n.respond_to?(:runtime_lookup)
        loc = locale.nil? ? (::I18n.respond_to?(:locale) ? ::I18n.locale : nil) : locale
        loc_str = ::I18n.respond_to?(:locale_name) ? ::I18n.locale_name(loc) : loc.to_s
        val = ::I18n.runtime_lookup(loc_str, "support.array.#{key}", nil)
        val.nil? ? fallback : val
      else
        fallback
      end
    end
    case length
    when 0 then +""
    when 1 then "#{self[0]}"
    when 2
      conn = options.key?(:two_words_connector) ? options[:two_words_connector] : i18n_conn.call("two_words_connector", " and ")
      "#{self[0]}#{conn}#{self[1]}"
    else
      words_conn = options.key?(:words_connector) ? options[:words_connector] : i18n_conn.call("words_connector", ", ")
      last_conn = options.key?(:last_word_connector) ? options[:last_word_connector] : i18n_conn.call("last_word_connector", ", and ")
      "#{self[0..-2].join(words_conn)}#{last_conn}#{self[-1]}"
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
    values.flatten!(1)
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
        options =
          if arguments.size == 1 && arguments.first.is_a?(::Proc)
            given = arguments.pop
            # Rails hands a lone lambda on, wrapped to merge what it answers.
            return @context.__send__(method, ->(*args) { deep_merge(@options, given.call(*args)) }, &block)
          elsif arguments.last.respond_to?(:to_hash)
            deep_merge(@options, arguments.pop.to_hash)
          else
            @options
          end
        @context.__send__(method, *arguments, **options, &block)
      end

      # Rails' `Hash#deep_merge`, which this runtime does not reopen Hash with.
      def deep_merge(base, other)
        return base.deep_merge(other) unless base.respond_to?(:merge)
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
  require "delegate"
  module ActiveSupport::Tryable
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

    # Not `(*args, **opts, &block)`: a trailing Hash the caller wrote with braces has to stay one.
    ruby2_keywords :try, :try!
  end

  class Object
    include ActiveSupport::Tryable
  end

  # A BasicObject: without its own, `try` reaches the wrapped object and misses the delegator's methods.
  class Delegator
    include ActiveSupport::Tryable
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
  module ActiveSupport
    module ClassAttribute
      def self.redefine(owner, name, hidden, value)
        if owner.singleton_class?
          on_module = owner.attached_object.is_a?(Module)
          redefine_method(owner, on_module ? hidden : name, private: on_module) { value }
        end
        redefine_method(owner.singleton_class, hidden, private: true) { value }
        redefine_method(owner.singleton_class, "#{hidden}=", private: true) do |new_value|
          if owner.equal?(self)
            value = new_value
          else
            ::ActiveSupport::ClassAttribute.redefine(self, name, hidden, new_value)
          end
        end
      end

      # Not `define_method` over the old one: Ruby warns of each redefinition under -w, as Rails silences it.
      def self.redefine_method(owner, name, private: false, &block)
        owner.send(:remove_method, name) if owner.method_defined?(name, false) || owner.private_method_defined?(name, false)
        owner.define_method(name, &block)
        owner.send(:private, name) if private
      end
    end
  end

  class Class
    def class_attribute(*attrs, instance_accessor: true, instance_reader: instance_accessor, instance_writer: instance_accessor, instance_predicate: true, default: nil)
      attrs.each do |name|
        raise TypeError, "#{name.inspect} is not a symbol nor a string" unless name.is_a?(Symbol) || name.is_a?(String)
        hidden = :"__class_attr_#{name}"
        define = ::ActiveSupport::ClassAttribute.method(:redefine_method)
        ::ActiveSupport::ClassAttribute.redefine(self, name, hidden, default)
        # `__send__`, not a plain call: the hidden pair is private and read through `self` of a subclass.
        define.call(singleton_class, name) { __send__(hidden) }
        define.call(singleton_class, "#{name}=") { |value| __send__(:"#{hidden}=", value); value }
        define.call(singleton_class, "#{name}?") { !!public_send(name) } if instance_predicate
        ivar = :"@#{name}"
        if instance_reader
          if singleton_class?
            define.call(self, name) { singleton_class.public_send(name) }
          else
            define.call(self, name) { instance_variable_defined?(ivar) ? instance_variable_get(ivar) : self.class.public_send(name) }
          end
          define.call(self, "#{name}?") { !!public_send(name) } if instance_predicate
        end
        define.call(self, "#{name}=") { |value| instance_variable_set(ivar, value) } if instance_writer
      end
    end
  end
end

# ActiveSupport's String inflections and Hash/Array extensions, for a receiver the analysis did not type, which the
# lowering would otherwise rewrite to the typed runtime's (`ActiveSupport.camelize(s)`): a gem's own code, such as
# simple_form's `options.reverse_merge!(…)`. Each only where ActiveSupport itself has not defined it.
class String
  unless method_defined?(:camelize)
    def camelize(first_letter = :upper)
      raise ArgumentError, "Invalid option, use either :upper or :lower." unless first_letter == :upper || first_letter == :lower
      s = first_letter == :lower ? sub(/\A\w/) { |m| m.downcase } : sub(/^[a-z\d]*/) { |m| m.capitalize }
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
      s = s.delete_suffix(" id") if !keep_id_suffix && end_with?("_id")
      s = s.downcase
      capitalize ? s.sub(/\A[[:alpha:]]/) { |m| m.upcase } : s
    end
  end

  unless method_defined?(:titleize)
    def titleize(keep_id_suffix: false)
      underscore.humanize(keep_id_suffix: keep_id_suffix).gsub(/\b(?<!\w['’`()])[[:lower:]]/) { |m| m.upcase }
    end
    alias_method :titlecase, :titleize unless method_defined?(:titlecase)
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

  unless method_defined?(:safe_constantize)
    def safe_constantize
      constantize
    rescue NameError => e
      # Not every NameError: one from the body of the file the constant is in is that file's own.
      raise unless e.name && (to_s.split("::").include?(e.name.to_s) || e.name.to_s == to_s)
      nil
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
    alias_method :reverse_update, :reverse_merge!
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

  unless method_defined?(:stringify_keys!)
    def stringify_keys!
      transform_keys!(&:to_s)
    end

    def symbolize_keys!
      transform_keys! { |key| key.to_sym rescue key }
    end
  end

  unless method_defined?(:deep_stringify_keys)
    def deep_transform_keys(&block)
      result = self.class.new
      each do |k, v|
        result[yield(k)] = _rh_deep_transform_value(v, &block)
      end
      result
    end

    def deep_transform_keys!(&block)
      keys.each do |k|
        v = delete(k)
        self[yield(k)] = _rh_deep_transform_value!(v, &block)
      end
      self
    end

    def _rh_deep_transform_value(value, &block)
      case value
      when Hash then value.deep_transform_keys(&block)
      when Array then value.map { |e| _rh_deep_transform_value(e, &block) }
      else value
      end
    end
    private :_rh_deep_transform_value

    def _rh_deep_transform_value!(value, &block)
      case value
      when Hash then value.deep_transform_keys!(&block)
      when Array then value.map! { |e| _rh_deep_transform_value!(e, &block) }
      else value
      end
    end
    private :_rh_deep_transform_value!

    def deep_stringify_keys
      deep_transform_keys(&:to_s)
    end

    def deep_stringify_keys!
      deep_transform_keys!(&:to_s)
    end

    def deep_symbolize_keys
      deep_transform_keys { |key| key.to_sym rescue key }
    end

    def deep_symbolize_keys!
      deep_transform_keys! { |key| key.to_sym rescue key }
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

      def assoc(key)
        super(convert_key(key))
      end

      def default(key = (no_key = true))
        no_key ? super() : super(convert_key(key))
      end

      def nested_under_indifferent_access
        self
      end

      # Not Hash's: that one looks the key up in C, past this class's `[]`.
      def to_proc = proc { |key| self[key] }

      # Not no-ops: an Integer key is kept as given until one of these.
      def stringify_keys = transform_keys(&:to_s)
      def stringify_keys! = transform_keys!(&:to_s)
      def deep_stringify_keys = deep_transform_keys(&:to_s)
      def deep_stringify_keys! = deep_transform_keys!(&:to_s)

      def deep_symbolize_keys
        ActiveSupport.deep_symbolize_keys(to_hash)
      end

      def deep_transform_keys(&block)
        ActiveSupport.deep_transform_keys(to_hash, &block).with_indifferent_access
      end

      def deep_transform_values(&block)
        ActiveSupport.deep_transform_values(to_hash, &block).with_indifferent_access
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
      def transform_keys(mapping = (no_mapping = true; nil), &block)
        return to_enum(:transform_keys) if no_mapping && !block
        raise TypeError, "no implicit conversion of nil into Hash" if mapping.nil? && !no_mapping
        self.class.new(mapping ? super(mapping, &block) : super(&block))
      end

      def transform_keys!(mapping = (no_mapping = true; nil), &block)
        return to_enum(:transform_keys!) if no_mapping && !block
        transformed = no_mapping ? transform_keys(&block) : transform_keys(mapping, &block)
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

      def deep_symbolize_keys
        to_hash.deep_symbolize_keys
      end

      def compact
        dup.tap(&:compact!)
      end

      def slice(*keys)
        self.class.new(super(*keys.map { |key| convert_key(key) }))
      end

      def except(*keys)
        self.class.new(super(*keys.map { |key| convert_key(key) }))
      end
      alias without except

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
        # Not `map`: an Array subclass stays one.
        when Array then value.dup.tap { |copy| copy.each_index { |i| copy[i] = plain(copy[i]) } }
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
        when Hash then value.nested_under_indifferent_access
        when Array
          value = value.dup unless assignment && !value.frozen?
          value.each_index { |i| value[i] = convert_value(value[i], assignment) }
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
    alias nested_under_indifferent_access with_indifferent_access
  end
  HashWithIndifferentAccess = ActiveSupport::HashWithIndifferentAccess unless defined?(::HashWithIndifferentAccess)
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

    def self.html_escape_once(s)
      SafeString.new(ActionView::ViewHelpers.html_escape_once(s))
    end

    def self.xml_name_escape(name)
      ActionView::ViewHelpers.xml_name_escape(name.to_s)
    end
  end
end

# On CRuby, `caller_locations` carries absolute paths rooted at the app root;
# pinning the root at boot (instead of re-reading `Dir.pwd` on every call)
# matches Rails' `Pathname` so `location.path.start_with?(Rails.root.join("app").to_s)`
# stays accurate and `Rails.root` / `Rails.public_path` do not drift when
# another thread or test calls `Dir.chdir`.
module Rails
  RH_APP_ROOT = begin
    dir = __dir__
    if dir && File.basename(dir) == "runtime" && File.exist?(File.expand_path("../boot.rb", dir))
      app_dir = File.expand_path("..", dir)
      (File.realpath(app_dir) == File.realpath(Dir.pwd) ? Dir.pwd : app_dir)
    else
      Dir.pwd
    end
  rescue SystemCallError
    Dir.pwd
  end.freeze

  def self.root
    AppPath.new(RH_APP_ROOT)
  end

  def self.public_path
    AppPath.new(File.join(RH_APP_ROOT, "public"))
  end
end

# CRuby `Pathname` parity for `Rails::AppPath` (`Rails.root` / `Rails.root.join(...)`):
# shared `runtime/ruby/rails.rb` keeps the minimal strict-target subset; on CRuby,
# delegate standard Pathname metadata/IO/path methods to stdlib `Pathname`.
require "pathname"
if defined?(Rails::AppPath)
  module Rails
    class AppPath
      def to_pathname
        Pathname.new(@base)
      end

      def mtime
        File.mtime(@base)
      end

      def atime
        File.atime(@base)
      end

      def ctime
        File.ctime(@base)
      end

      def birthtime
        File.birthtime(@base)
      end

      def size
        File.size(@base)
      end

      def size?
        File.size?(@base)
      end

      def stat
        File.stat(@base)
      end

      def lstat
        File.lstat(@base)
      end

      def empty?
        to_pathname.empty?
      end

      def zero?
        File.zero?(@base)
      end

      def readable?
        File.readable?(@base)
      end

      def writable?
        File.writable?(@base)
      end

      def executable?
        File.executable?(@base)
      end

      def symlink?
        File.symlink?(@base)
      end

      def extname
        File.extname(@base)
      end

      def read(*args, **kwargs)
        args.empty? && kwargs.empty? ? File.read(@base) : File.read(@base, *args, **kwargs)
      end

      def binread(*args)
        File.binread(@base, *args)
      end

      def write(*args, **kwargs)
        File.write(@base, *args, **kwargs)
      end

      def binwrite(*args)
        File.binwrite(@base, *args)
      end

      def delete
        to_pathname.delete
      end
      alias unlink delete

      def mkpath
        to_pathname.mkpath
        self
      end

      def mkdir(*args)
        Dir.mkdir(@base, *args)
      end

      def rmdir
        Dir.rmdir(@base)
      end

      def rmtree
        to_pathname.rmtree
      end

      def open(*args, **kwargs, &block)
        File.open(@base, *args, **kwargs, &block)
      end

      def each_line(*args, **kwargs, &block)
        File.foreach(@base, *args, **kwargs, &block)
      end

      def basename(*args)
        AppPath.new(to_pathname.basename(*args).to_s)
      end

      def dirname
        AppPath.new(File.dirname(@base))
      end

      def parent
        AppPath.new(to_pathname.parent.to_s)
      end

      def realpath(basedir = nil)
        AppPath.new(to_pathname.realpath(basedir).to_s)
      end

      def realdirpath(basedir = nil)
        AppPath.new(to_pathname.realdirpath(basedir).to_s)
      end

      def relative_path_from(other)
        base = other.is_a?(AppPath) ? other.to_pathname : Pathname.new(other.to_s)
        AppPath.new(to_pathname.relative_path_from(base).to_s)
      end

      def sub_ext(ext)
        AppPath.new(to_pathname.sub_ext(ext).to_s)
      end

      def sub(*args, &block)
        AppPath.new(to_pathname.sub(*args, &block).to_s)
      end

      def cleanpath
        AppPath.new(to_pathname.cleanpath.to_s)
      end

      def children(with_directory = true)
        to_pathname.children(with_directory).map { |p| AppPath.new(p.to_s) }
      end

      def glob(pattern, *args, &block)
        if block_given?
          to_pathname.glob(pattern, *args) { |p| yield AppPath.new(p.to_s) }
        else
          to_pathname.glob(pattern, *args).map { |p| AppPath.new(p.to_s) }
        end
      end

      def ==(other)
        return @base == other.to_s if other.is_a?(AppPath) || other.is_a?(Pathname)
        false
      end

      def eql?(other)
        other.is_a?(AppPath) && @base == other.to_s
      end

      def hash
        @base.hash
      end

      def <=>(other)
        return to_pathname <=> other.to_pathname if other.is_a?(AppPath)
        return to_pathname <=> other if other.is_a?(Pathname)
        nil
      end
    end
  end
end

# I18n.transliterate backed by ActiveSupport::Inflector.transliterate
# (accepting the I18n gem's keyword arguments such as `replacement:` and `locale:`).
module I18n
  unless respond_to?(:transliterate)
    def self.transliterate(string, locale: nil, replacement: nil, **_options)
      ActiveSupport::Inflector.transliterate(string.to_s, replacement.nil? ? "?" : replacement.to_s)
    end
  end
end

# Rails / i18n `I18n.exists?(key, locale = nil, **options)` (called by gems
# like `json_schemer` and app code to check whether a translation key exists).
module I18n
  unless respond_to?(:exists?)
    def self.exists?(key, _locale = nil, locale: nil, scope: nil, **_options)
      target_locale = locale.nil? ? _locale : locale
      loc = target_locale.nil? ? self.locale.to_s : locale_name(target_locale)
      scope_str = scope_text(scope)
      full = normalize_key(scope_str.empty? ? key.to_s : "#{scope_str}.#{key}")
      leaves = runtime_leaves
      nodes = runtime_nodes
      opaque = runtime_opaque
      runtime_chain(loc).any? do |l|
        k = "#{l}.#{full}"
        leaves.key?(k) || nodes.key?(k) || opaque.key?(k)
      end
    rescue Errno::ENOENT
      false
    end
  end

  # CRuby `I18n::Config` parity for gems (e.g. `i18n` gem's `I18n::Base#translate`)
  # that read `config.backend`, `config.available_locales_set`, `config.exception_handler`,
  # and `config.interpolation_patterns` directly on `I18n.config`.
  class RoundhouseBackend
    def translate(locale, key, options = {})
      opts = options.is_a?(Hash) ? options.merge(locale: locale) : { locale: locale }
      I18n.translate_any(key, opts, "", false, true)
    rescue I18n::MissingTranslationData
      if defined?(I18n::MissingTranslation)
        throw(:exception, I18n::MissingTranslation.new(locale, key, opts))
      end
      raise
    end

    def exists?(locale, key, options = {})
      opts = options.is_a?(Hash) ? options : {}
      I18n.exists?(key, locale: locale, scope: opts[:scope])
    end

    def localize(locale, object, format = :default, options = {})
      I18n.localize(object, format: format, locale: locale)
    end

    def transliterate(locale, string, replacement = nil)
      I18n.transliterate(string, locale: locale, replacement: replacement)
    end

    def available_locales
      I18n.available_locales
    end

    def reload!; nil; end
    def eager_load!; nil; end
  end unless const_defined?(:RoundhouseBackend, false)

  module RoundhouseCrubyConfigIdentity
    def config
      return super unless defined?(I18nHost)
      active = Thread.current[:__rh_i18n_config]
      host_name = I18nHost.config_name
      host_locale = I18nHost.locale_name
      if active.nil? || config_name_of(active) != host_name
        active = config_named(host_name, host_locale)
        Thread.current[:__rh_i18n_config] = active
      elsif active.locale_name != host_locale
        active.instance_variable_set(:@locale_name, host_locale)
      end
      active
    end

    def config=(value)
      return super unless defined?(I18nHost)
      prev = Thread.current[:__rh_i18n_config]
      if !prev.nil? && !prev.equal?(value)
        prev.instance_variable_set(:@locale_name, I18nHost.locale_name)
      end
      Thread.current[:__rh_i18n_config] = value
      if value.nil?
        I18nHost.set_config_name("")
        I18nHost.set_locale_name("")
      else
        I18nHost.set_config_name(config_name_of(value))
        I18nHost.set_locale_name(value.locale_name)
      end
      value
    end
  end
  singleton_class.prepend(RoundhouseCrubyConfigIdentity) unless singleton_class < RoundhouseCrubyConfigIdentity

  class Config
    def locale
      if equal?(Thread.current[:__rh_i18n_config])
        @locale_name = I18nHost.locale_name
      end
      if !@locale_name.to_s.empty?
        found = I18n.available_named(@locale_name)
        return found unless found.nil?
        I18nHost.locale_symbol(@locale_name)
      else
        default_locale
      end
    end unless method_defined?(:locale)

    def locale=(value)
      active = equal?(Thread.current[:__rh_i18n_config])
      if value.nil?
        @locale_name = ""
        I18nHost.set_locale_name("") if active
        return default_locale
      end
      checked = I18n.checked_locale(value)
      @locale_name = checked.to_s
      I18nHost.set_locale_name(@locale_name) if active
      checked
    end unless method_defined?(:locale=)

    def enforce_available_locales
      I18n.enforce_available_locales
    end unless method_defined?(:enforce_available_locales)

    def backend
      stored = I18n::Config.instance_variable_get(:@rh_backend)
      return stored unless stored.nil?
      I18n::Config.instance_variable_set(:@rh_backend, I18n::RoundhouseBackend.new)
    end unless method_defined?(:backend)

    def backend=(value)
      I18n::Config.instance_variable_set(:@rh_backend, value)
    end unless method_defined?(:backend=)

    def available_locales_set
      require "set"
      set = Set.new
      available_locales.each do |loc|
        set << loc.to_sym
        set << loc.to_s
      end
      set
    end unless method_defined?(:available_locales_set)

    def available_locales_initialized?
      true
    end unless method_defined?(:available_locales_initialized?)

    def clear_available_locales_set
      nil
    end unless method_defined?(:clear_available_locales_set)

    def exception_handler
      if I18n::Config.instance_variable_defined?(:@rh_exception_handler)
        return I18n::Config.instance_variable_get(:@rh_exception_handler)
      end
      default = defined?(I18n::ExceptionHandler) ? I18n::ExceptionHandler.new : nil
      I18n::Config.instance_variable_set(:@rh_exception_handler, default)
    end unless method_defined?(:exception_handler)

    def exception_handler=(value)
      I18n::Config.instance_variable_set(:@rh_exception_handler, value)
    end unless method_defined?(:exception_handler=)

    def interpolation_patterns
      stored = I18n::Config.instance_variable_get(:@rh_interpolation_patterns)
      return stored unless stored.nil?
      default = if defined?(I18n::DEFAULT_INTERPOLATION_PATTERNS)
        Array(I18n::DEFAULT_INTERPOLATION_PATTERNS).dup
      else
        [/%\{([^}]+)\}/]
      end
      I18n::Config.instance_variable_set(:@rh_interpolation_patterns, default)
    end unless method_defined?(:interpolation_patterns)

    def interpolation_patterns=(value)
      I18n::Config.instance_variable_set(:@rh_interpolation_patterns, value)
    end unless method_defined?(:interpolation_patterns=)
  end
end

# ActiveSupport's `core_ext/object/json.rb`: `#as_json(options = nil)` on Ruby
# core classes so tests and app code calling `.as_json` on Hashes, Arrays,
# Times, Dates, or scalars behave as in Rails.
require "time"
require "date"

class Object
  unless method_defined?(:as_json)
    def as_json(options = nil)
      if respond_to?(:to_hash)
        to_hash.as_json(options)
      else
        h = {}
        instance_variables.each { |iv| h[iv.to_s.delete_prefix("@")] = instance_variable_get(iv) }
        h.as_json(options)
      end
    end
  end
end

[NilClass, TrueClass, FalseClass, Numeric, String].each do |klass|
  klass.define_method(:as_json) { |_options = nil| self } unless klass.method_defined?(:as_json, false)
end

class Symbol
  unless method_defined?(:as_json, false)
    def as_json(_options = nil)
      to_s
    end
  end
end

module Enumerable
  unless method_defined?(:as_json, false)
    def as_json(options = nil)
      to_a.as_json(options)
    end
  end
end

class Array
  unless method_defined?(:as_json, false)
    def as_json(options = nil)
      map { |v| options ? v.as_json(options.dup) : v.as_json }
    end
  end
end

class Hash
  unless method_defined?(:as_json, false)
    def as_json(options = nil)
      subset = if options
        if (attrs = options[:only])
          slice(*Array(attrs))
        elsif (attrs = options[:except])
          except(*Array(attrs))
        else
          self
        end
      else
        self
      end
      result = {}
      subset.each do |k, v|
        result[k.to_s] = options ? v.as_json(options.dup) : v.as_json
      end
      result
    end
  end
end

class Time
  unless method_defined?(:as_json, false)
    def as_json(_options = nil)
      if defined?(ActiveSupport::JSON) && ActiveSupport::JSON.respond_to?(:time_json)
        ActiveSupport::JSON.time_json(self)
      else
        iso8601(3)
      end
    end
  end
end

class Date
  unless method_defined?(:as_json, false)
    def as_json(_options = nil)
      iso8601
    end
  end
end

# Rails' `ActionController::Parameters` (distinct from `Hash`, as in Rails 5+):
# tests and app helpers pass `ActionController::Parameters.new(...)` into model
# sanitizers or strong-parameter boundaries.
module ActionController
  unless const_defined?(:Parameters, false)
    class Parameters
      def initialize(parameters = {})
        @parameters = {}
        (parameters || {}).each do |k, v|
          @parameters[k.to_s] = convert_value(v)
        end
        @permitted = false
      end

      def permitted?
        @permitted
      end

      def permit!
        @permitted = true
        @parameters.each_value do |v|
          v.permit! if v.is_a?(Parameters)
          v.each { |item| item.permit! if item.is_a?(Parameters) } if v.is_a?(Array)
        end
        self
      end

      def [](key)
        @parameters[key.to_s]
      end

      def []=(key, value)
        @parameters[key.to_s] = convert_value(value)
      end

      def fetch(key, *args, &block)
        @parameters.fetch(key.to_s, *args, &block)
      end

      def dig(*keys)
        return nil if keys.empty?
        cur = self[keys.first]
        keys[1..].each do |k|
          return nil if cur.nil?
          cur = cur.is_a?(Parameters) ? cur[k] : (cur.respond_to?(:[]) ? cur[k] : nil)
        end
        cur
      end

      def key?(key)
        @parameters.key?(key.to_s)
      end
      alias has_key? key?
      alias include? key?

      def keys
        @parameters.keys
      end

      def values
        @parameters.values
      end

      def empty?
        @parameters.empty?
      end

      def blank?
        @parameters.empty?
      end

      def present?
        !blank?
      end

      def each(&block)
        return enum_for(:each) unless block
        @parameters.each(&block)
        self
      end
      alias each_pair each

      def slice(*keys)
        sub = self.class.new
        keys.each do |k|
          ks = k.to_s
          sub[ks] = @parameters[ks] if @parameters.key?(ks)
        end
        sub.permit! if @permitted
        sub
      end

      def except(*keys)
        drop = keys.map(&:to_s)
        sub = self.class.new(@parameters.reject { |k, _| drop.include?(k) })
        sub.permit! if @permitted
        sub
      end

      def merge(other)
        # Not `to_unsafe_h` for Parameters: the result keeps this side's permission, so an unpermitted operand has to raise here.
        other_h = other.to_h
        sub = self.class.new(@parameters.merge(other_h.transform_keys(&:to_s)))
        sub.permit! if @permitted
        sub
      end

      def require(key)
        val = self[key]
        if val.nil? || (val.respond_to?(:empty?) && val.empty?)
          raise ActionController::ParameterMissing, key if defined?(ActionController::ParameterMissing)
          raise KeyError, "param is missing or the value is empty: #{key}"
        end
        val
      end

      def permit(*filters)
        out = {}
        filters.each do |f|
          if f.is_a?(Hash)
            f.each do |k, v|
              ks = k.to_s
              next unless @parameters.key?(ks)
              val = @parameters[ks]
              if v.is_a?(Array) && v.empty? && val.is_a?(Array)
                out[ks] = val.select { |item| scalar?(item) }
              elsif v.is_a?(Array) && val.is_a?(Array)
                out[ks] = val.filter_map { |item| item.is_a?(Parameters) ? item.permit(*v) : nil }
              elsif v.is_a?(Array) && val.is_a?(Parameters)
                out[ks] = val.permit(*v)
              elsif v.is_a?(Hash) && v.empty? && val.is_a?(Parameters)
                sub = self.class.new(val.to_unsafe_h)
                sub.permit!
                out[ks] = sub
              elsif v.is_a?(Hash) && val.is_a?(Array)
                out[ks] = val.filter_map { |item| item.is_a?(Parameters) ? item.permit(v) : nil }
              elsif v.is_a?(Hash) && val.is_a?(Parameters)
                out[ks] = val.permit(v)
              end
            end
          else
            ks = f.to_s
            out[ks] = @parameters[ks] if @parameters.key?(ks) && scalar?(@parameters[ks])
          end
        end
        res = self.class.new(out)
        res.permit!
        res
      end

      def to_unsafe_h
        @parameters.transform_values { |v| unwrap_value(v) }
      end
      alias to_unsafe_hash to_unsafe_h

      def to_h
        raise "unable to convert unpermitted parameters to hash" unless @permitted
        to_unsafe_h
      end
      alias to_hash to_h

      def stringify_keys
        to_unsafe_h
      end

      def as_json(options = nil)
        to_unsafe_h.as_json(options)
      end

      def ==(other)
        other.is_a?(Parameters) && @permitted == other.permitted? && @parameters == other.instance_variable_get(:@parameters)
      end

      def inspect
        "#<ActionController::Parameters #{@parameters.inspect} permitted: #{@permitted}>"
      end

      private

      def scalar?(v)
        return true if v.nil? || v.is_a?(String) || v.is_a?(Symbol) || v.is_a?(Numeric) || v == true || v == false
        return true if v.is_a?(Time) || v.is_a?(IO)
        return true if defined?(Date) && v.is_a?(Date)
        return true if defined?(StringIO) && v.is_a?(StringIO)
        return true if defined?(ActionDispatch::Http::UploadedFile) && v.is_a?(ActionDispatch::Http::UploadedFile)
        return true if defined?(Rack::Test::UploadedFile) && v.is_a?(Rack::Test::UploadedFile)
        false
      end

      def convert_value(v)
        case v
        when Hash then self.class.new(v)
        when Array then v.map { |item| convert_value(item) }
        else v
        end
      end

      def unwrap_value(v)
        case v
        when Parameters then v.to_unsafe_h
        when Array then v.map { |item| unwrap_value(item) }
        else v
        end
      end
    end
  end
end

# Rails 7.1+ `ActiveSupport::BroadcastLogger` subset on `Rails::Logger`:
# `broadcast_to(*loggers)` and `stop_broadcasting_to(logger)` forward log lines
# to attached loggers (e.g. StringIO loggers captured in tests).
if defined?(Rails::Logger)
  module Rails
    class Logger
      def broadcasts
        @broadcasts ||= []
      end

      def broadcast_to(*loggers)
        loggers.flatten.each { |l| broadcasts << l unless l.nil? || broadcasts.include?(l) }
        self
      end

      def stop_broadcasting_to(logger)
        broadcasts.delete(logger)
        self
      end

      def _rh_local_level_key
        @__rh_local_level_key ||= :"__rh_rails_logger_local_level_#{object_id}"
      end

      def _rh_coerce_level(value)
        return value if value.is_a?(Integer)
        idx = Rails::Logger::SEVERITIES.index(value.to_s.downcase)
        raise ArgumentError, "invalid log level: #{value}" if idx.nil?
        idx
      end

      def local_level
        Thread.current[_rh_local_level_key]
      end

      def local_level=(value)
        Thread.current[_rh_local_level_key] = value.nil? ? nil : _rh_coerce_level(value)
      end

      def level
        local_level || (@level || 0)
      end

      def _rh_target_accepts?(target, lvl, sev, silenced)
        return false unless target.respond_to?(lvl)
        base = target.respond_to?(:level) && target.level.is_a?(Integer) ? target.level : 0
        threshold = silenced ? (base > silenced ? base : silenced) : base
        threshold <= sev
      end

      def _rh_accepts?(lvl, sev)
        silenced = local_level
        self_threshold = silenced || (@level || 0)
        return true if lvl != :debug && self_threshold <= sev
        broadcasts.any? { |b| _rh_target_accepts?(b, lvl, sev, silenced) }
      end

      def debug?
        _rh_accepts?(:debug, 0)
      end

      def info?
        _rh_accepts?(:info, 1)
      end

      def warn?
        _rh_accepts?(:warn, 2)
      end

      def error?
        _rh_accepts?(:error, 3)
      end

      def fatal?
        _rh_accepts?(:fatal, 4)
      end

      def silence(temporary_level = 3)
        previous = local_level
        self.local_level = temporary_level
        yield self
      ensure
        Thread.current[_rh_local_level_key] = previous
      end

      { debug: 0, info: 1, warn: 2, error: 3, fatal: 4 }.each do |lvl, sev|
        orig = :"_rh_orig_#{lvl}"
        next if method_defined?(orig)
        alias_method orig, lvl
        tag = lvl.to_s.upcase.freeze
        define_method(lvl) do |message = nil, &block|
          silenced = local_level
          self_threshold = silenced || (@level || 0)
          self_accepts = lvl != :debug && self_threshold <= sev
          targets = broadcasts.select { |b| _rh_target_accepts?(b, lvl, sev, silenced) }
          return nil unless self_accepts || !targets.empty?
          msg = message.nil? && block ? block.call : message
          if self_accepts
            if silenced.nil?
              __send__(orig, msg)
            else
              Rails.log_line("[rails] #{tag} #{msg}")
            end
          end
          targets.each { |b| b.public_send(lvl, msg) }
          nil
        end
      end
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
      return nil if value.nil?
      return "" if value.is_a?(Hash) || value.is_a?(Array)
      return value if value.respond_to?(:original_filename)
      value.is_a?(String) ? value + "" : value.to_s
    end

    def permitted(acc, params, key, name)
      acc[name] = Params.scalar(params, key) if Params.provided(params, key) || Params.nil_sent(params, key)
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
    class Digest
      class << self
        def hash_digest_class=(klass)
          raise ArgumentError, "#{klass} is expected to implement hexdigest class method" unless klass.respond_to?(:hexdigest)
          @hash_digest_class = klass
        end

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
  unless ActiveSupport::Digest.respond_to?(:hexdigest_from_digest)
    ActiveSupport::Digest.define_singleton_method(:hexdigest_from_digest) do |digest|
      digest.hexdigest[0, 32]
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
      module InstantiationListeningCache
        SUBSCRIBER_MUTEX = Mutex.new

        def subscribe(*args, **kwargs, &block)
          SUBSCRIBER_MUTEX.synchronize { super }
        end

        def unsubscribe(subscriber)
          SUBSCRIBER_MUTEX.synchronize { super }
        end

        def refresh_listening
          super
          @instantiation_listening = listening?("instantiation.active_record")
          nil
        end

        def instantiation_listening?
          @instantiation_listening == true
        end
      end
      if respond_to?(:listening?) && respond_to?(:refresh_listening)
        singleton_class.prepend(InstantiationListeningCache) unless singleton_class.ancestors.include?(InstantiationListeningCache)
        @instantiation_listening = listening?("instantiation.active_record")
      end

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

      # Hash subclass for `"sql.active_record"` notification payloads that defers
      # `sql_binds_for` extraction until `:binds` is actually accessed, while
      # preserving the full Hash contract (`key?`, `fetch`, `dig`, `slice`,
      # `keys`, iteration, equality, JSON serialization, and frozen-payload safety).
      class LazySqlPayload < Hash
        HASH_STORE = Hash.instance_method(:[]=)
        HASH_TO_H = Hash.instance_method(:to_h)
        HASH_EACH = Hash.instance_method(:each)
        HASH_EACH_VALUE = Hash.instance_method(:each_value)

        def self.from_hash(hash, raw_sql = nil)
          out = new(raw_sql || hash[:sql])
          hash.each { |k, v| out[k] = v }
          out.freeze if hash.frozen?
          out
        end

        def initialize(raw_sql = nil, sql_normalized: false)
          super()
          @__rh_raw_sql = raw_sql
          @__rh_binds_pending = true
          @__rh_sql_normalized = sql_normalized
        end

        def __rh_sql_normalized?
          @__rh_sql_normalized == true
        end

        def __rh_mark_sql_normalized!
          @__rh_sql_normalized = true
        end

        def initialize_copy(orig)
          super
          @__rh_raw_sql = orig.instance_variable_get(:@__rh_raw_sql)
          @__rh_binds_pending = orig.instance_variable_get(:@__rh_binds_pending)
          @__rh_sql_normalized = orig.instance_variable_get(:@__rh_sql_normalized)
        end

        def __rh_compute_binds
          ActiveSupport::Notifications.sql_binds_for(@__rh_raw_sql || super_fetch_sql)
        end
        private :__rh_compute_binds

        def super_fetch_sql
          Hash.instance_method(:[]).bind_call(self, :sql)
        end
        private :super_fetch_sql

        def __rh_materialize_hash
          return self unless @__rh_binds_pending
          val = __rh_compute_binds
          if frozen?
            out = HASH_TO_H.bind_call(self)
            out[:binds] = val
            out
          else
            @__rh_binds_pending = false
            HASH_STORE.bind_call(self, :binds, val)
            self
          end
        end
        private :__rh_materialize_hash

        def [](key)
          if key == :binds && @__rh_binds_pending
            val = __rh_compute_binds
            unless frozen?
              @__rh_binds_pending = false
              HASH_STORE.bind_call(self, :binds, val)
            end
            return val
          end
          super
        end

        def []=(key, val)
          return super if frozen?
          @__rh_binds_pending = false if key == :binds
          super
        end
        alias store []=

        def delete(key, &block)
          if key == :binds && @__rh_binds_pending
            return super if frozen?
            val = __rh_compute_binds
            @__rh_binds_pending = false
            return val
          end
          super
        end

        def fetch(key, *args, &block)
          return self[:binds] if key == :binds && @__rh_binds_pending
          super
        end

        def dig(key, *rest)
          if key == :binds && @__rh_binds_pending
            val = self[:binds]
            return rest.empty? ? val : (val.nil? ? nil : val.dig(*rest))
          end
          super
        end

        def key?(key)
          (key == :binds && @__rh_binds_pending) || super
        end
        alias has_key? key?
        alias include? key?
        alias member? key?

        def keys
          @__rh_binds_pending ? (super << :binds) : super
        end

        def size
          @__rh_binds_pending ? (super + 1) : super
        end
        alias length size

        def empty?
          @__rh_binds_pending ? false : super
        end

        def slice(*ks)
          return super unless @__rh_binds_pending && ks.include?(:binds)
          __rh_materialize_hash.slice(*ks)
        end

        def except(*ks)
          return super unless @__rh_binds_pending
          return Hash.instance_method(:except).bind_call(self, *ks) if ks.include?(:binds)
          __rh_materialize_hash.except(*ks)
        end

        def values_at(*ks)
          return super unless @__rh_binds_pending && ks.include?(:binds)
          __rh_materialize_hash.values_at(*ks)
        end

        def fetch_values(*ks, &block)
          return super unless @__rh_binds_pending && ks.include?(:binds)
          __rh_materialize_hash.fetch_values(*ks, &block)
        end

        def assoc(key)
          return [:binds, self[:binds]] if key == :binds && @__rh_binds_pending
          super
        end

        def values
          @__rh_binds_pending ? __rh_materialize_hash.values : super
        end

        def each(&block)
          return super unless @__rh_binds_pending
          HASH_EACH.bind_call(__rh_materialize_hash, &block)
        end
        alias each_pair each

        def each_key(&block)
          return super unless @__rh_binds_pending
          return enum_for(:each_key) unless block
          keys.each(&block)
          self
        end

        def each_value(&block)
          return super unless @__rh_binds_pending
          HASH_EACH_VALUE.bind_call(__rh_materialize_hash, &block)
        end

        def merge(*others, &block)
          return super unless @__rh_binds_pending
          return __rh_materialize_hash.merge(*others, &block) if block
          out = dup
          others.each do |other|
            other.each { |k, v| out[k] = v }
          end
          out
        end

        def select(&block)
          @__rh_binds_pending ? __rh_materialize_hash.select(&block) : super
        end

        def reject(&block)
          @__rh_binds_pending ? __rh_materialize_hash.reject(&block) : super
        end

        def transform_values(&block)
          @__rh_binds_pending ? __rh_materialize_hash.transform_values(&block) : super
        end

        def transform_keys(&block)
          @__rh_binds_pending ? __rh_materialize_hash.transform_keys(&block) : super
        end

        def to_h(&block)
          m = __rh_materialize_hash
          block ? HASH_TO_H.bind_call(m, &block) : HASH_TO_H.bind_call(m)
        end

        def to_a
          @__rh_binds_pending ? __rh_materialize_hash.to_a : super
        end

        def to_hash
          @__rh_binds_pending ? to_h : self
        end

        def ==(other)
          @__rh_binds_pending ? to_h == other : super
        end

        def eql?(other)
          @__rh_binds_pending ? to_h.eql?(other) : super
        end

        def inspect
          @__rh_binds_pending ? to_h.inspect : super
        end
        alias to_s inspect

        def to_json(*args)
          to_h.to_json(*args)
        end

        def as_json(*args)
          h = to_h
          h.respond_to?(:as_json) ? h.as_json(*args) : h
        end
      end

      module LazySqlPublishWrapper
        def publish(name, started, finished, payload)
          if name == "sql.active_record" && payload.is_a?(Hash) && !payload.is_a?(LazySqlPayload) && !payload.key?(:binds)
            payload = LazySqlPayload.from_hash(payload)
          end
          super(name, started, finished, payload)
        end
      end
      singleton_class.prepend(LazySqlPublishWrapper)

      class Subscriber
        def event_listener_for?(listener)
          return false if listener.nil?
          procish = (listener.respond_to?(:arity) && listener.respond_to?(:parameters)) ? listener : listener.method(:call)
          procish.arity == 1 && procish.parameters.length == 1
        end

        def notify(name, start, finish, wall, payload)
          if name == "sql.active_record" && payload.is_a?(Hash) && !payload.is_a?(LazySqlPayload) && !payload.key?(:binds)
            payload = LazySqlPayload.from_hash(payload)
          end
          if (@event_listener.nil? ? event_listener_for?(@listener) : @event_listener)
            cpu_ms = Thread.current[:active_support_event_cpu_ms] || 0.0
            gc_ms = Thread.current[:active_support_event_gc_ms] || 0.0
            @listener.call(Event.new(name, Time.at(wall + start), Time.at(wall + finish), nil, payload, finish - start, cpu_ms, gc_ms))
          elsif @monotonic
            @listener.call(name, start, finish, nil, payload)
          else
            @listener.call(name, Time.at(wall + start), Time.at(wall + finish), nil, payload)
          end
          nil
        end
      end

      def self.__rh_build_sql_payload(statement, cached)
        norm_sql = respond_to?(:_rh_normalize_notification_sql) ? _rh_normalize_notification_sql(statement) : statement
        qn = Thread.current[:__rh_sql_query_name]
        qname = (qn && qn != "SQL") ? qn : "SQL"
        payload = LazySqlPayload.new(statement, sql_normalized: true)
        payload[:sql] = norm_sql
        payload[:name] = qname
        payload[:cached] = true if cached
        payload[:connection] = Fiber[:rh_last_sql_connection] || (ActiveRecord::Base.connection if defined?(ActiveRecord::Base) && ActiveRecord::Base.respond_to?(:connection))
        if !cached && norm_sql.is_a?(String) && norm_sql.match?(/\A\s*(?:INSERT|UPDATE|DELETE)\b/i) && defined?(Db) && Db.respond_to?(:changes)
          payload[:affected_rows] = Db.changes
        end
        payload
      end

      def self.sql_publish(statement, spent, cached)
        Thread.current[:active_support_publishing_sql] = true
        begin
          finish = monotonic_now
          payload = __rh_build_sql_payload(statement, cached)
          publish("sql.active_record", finish - spent, finish, payload)
        ensure
          Thread.current[:active_support_publishing_sql] = false
        end
        nil
      end

      def self.sql(statement, spent = 0.0)
        return nil unless @process_listening || @sql_listening || listening?("sql.active_record")
        return nil if Thread.current[:active_support_publishing_sql] == true
        elapsed = spent.to_f
        elapsed = 0.0 if elapsed < 0.0
        stack = Thread.current[:active_support_process_stack]
        frame = stack && !stack.empty? ? stack.last : nil
        if frame
          frame[:queries] += 1
          frame[:db_ms] += elapsed * 1000.0
        end
        if @sql_listening || listening?("sql.active_record")
          Thread.current[:active_support_publishing_sql] = true
          begin
            finish = monotonic_now
            start = finish - elapsed
            payload = __rh_build_sql_payload(statement, false)
            publish("sql.active_record", start, finish, payload)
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
        Thread.current[:active_support_render_collection_depths] = []
        Thread.current[:active_support_render_collection_counts] = []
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

# ActiveSupport's `Hash#assert_valid_keys(*valid_keys)` (core_ext/hash/keys.rb).
class Hash
  unless method_defined?(:assert_valid_keys)
    def assert_valid_keys(*valid_keys)
      valid_keys.flatten!
      each_key do |k|
        unless valid_keys.include?(k)
          raise ArgumentError, "Unknown key: #{k.inspect}. Valid keys are: #{valid_keys.map(&:inspect).join(', ')}"
        end
      end
      self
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

      # Preserve document order AND duplicate blob citations in `attachable_ids`
      # on CRuby (the shared runtime dedupes IDs for strict-target `.uniq`),
      # matching Rails' `ActionText::Content#attachables`.
      def attachable_ids(model_name)
        out = []
        attachments.each do |att|
          sgid = att.attributes.fetch("sgid", "")
          if sgid != "" && ActionText::SignedGlobalId.model_of(sgid) == model_name
            id = ActionText::SignedGlobalId.id_of(sgid)
            out << id if id != 0
          end
        end
        out
      end
    end
  end
end

# CRuby `Rails::Application` Proc parameter filters (e.g.
# `config.filter_parameters += [->(_key, value) { ... }]`): appended to
# `config_filter_parameters` via a prepended module so generated subclasses'
# `def config_filter_parameters` still supply literal filters first.
if defined?(Rails::Application)
  module RoundhouseCrubyFilterParameterProcs
    def add_cruby_filter_parameter_proc(filter_proc)
      (@__rh_cruby_filter_parameter_procs ||= []) << filter_proc
      self
    end

    def config_filter_parameters
      base = super
      extras = @__rh_cruby_filter_parameter_procs
      extras && !extras.empty? ? (base + extras) : base
    end
  end
  Rails::Application.prepend(RoundhouseCrubyFilterParameterProcs)
end

module ActiveSupport
  SafeBuffer = ::SafeString unless const_defined?(:SafeBuffer, false)

  # Rails' `ActiveSupport::CurrentAttributes.reset_all`: reset every
  # thread-local CurrentAttributes instance (stored by `ingest::current_attributes`
  # under `:__current_attrs_*`) after each request and around each test.
  def self.reset_current_attributes!
    thread = Thread.current
    cache = (@__rh_ca_key_cache ||= {})
    keys = thread.keys
    i = 0
    n = keys.length
    while i < n
      key = keys[i]
      is_ca = cache[key]
      if is_ca.nil?
        is_ca = key.name.start_with?("__current_attrs_")
        cache[key] = is_ca if cache.size < 256
      end
      if is_ca
        instance = thread[key]
        if instance.respond_to?(:reset)
          instance.reset
        else
          thread[key] = nil
        end
      end
      i += 1
    end
    nil
  end

  unless const_defined?(:StringInquirer, false)
    class StringInquirer < String
      def method_missing(method_name, *args, &block)
        name = method_name.to_s
        if name.end_with?("?") && args.empty? && block.nil?
          self == name.delete_suffix("?")
        else
          super
        end
      end

      def respond_to_missing?(method_name, include_private = false)
        method_name.to_s.end_with?("?") || super
      end
    end
  end

  unless const_defined?(:EnvironmentInquirer, false)
    class EnvironmentInquirer < StringInquirer
      LOCAL_ENVIRONMENTS = %w[development test].freeze

      def initialize(env)
        raise ArgumentError, "'local' is a reserved environment name" if env.to_s == "local"
        super(env.to_s)
      end

      def local?
        LOCAL_ENVIRONMENTS.include?(self)
      end
    end
  end

  # Return a real `TZInfo::Timezone` from `ActiveSupport::TimeZone#tzinfo` on
  # CRuby when the `tzinfo` gem is available (matching Rails and enabling
  # scheduling gems such as `et-orbi` / `fugit` that check `is_a?(TZInfo::Timezone)`),
  # falling back to `ActiveSupport::TimeZoneInfo` when `tzinfo` is absent.
  if const_defined?(:TimeZone)
    module TimeZoneTzinfoReal
      def tzinfo
        info = super
        return info unless info.is_a?(ActiveSupport::TimeZoneInfo)
        info._tzinfo_real || info
      end
    end
    TimeZone.prepend(TimeZoneTzinfoReal)
  end

  # Extend `ActiveSupport::TimeZoneInfo` on CRuby with TZInfo period/offset
  # conversion methods used by scheduling gems (e.g. `et-orbi` / `fugit`).
  class TimeZoneInfo
    def _tzinfo_real
      return @__tzinfo_real if defined?(@__tzinfo_real)
      @__tzinfo_real = begin
        require "tzinfo" unless defined?(::TZInfo::Timezone)
        ::TZInfo::Timezone.get(@name)
      rescue LoadError, StandardError
        nil
      end
    end

    def utc_to_local(time)
      if (real = _tzinfo_real)
        return real.utc_to_local(time)
      end
      zone = ActiveSupport::TimeZone.lookup(@name)
      t = time.respond_to?(:to_time) ? time.to_time : time
      if zone && zone.respond_to?(:at)
        zoned = zone.at(t.utc)
        return Time.utc(zoned.year, zoned.month, zoned.day, zoned.hour, zoned.min, zoned.sec, zoned.usec)
      end
      offset = zone ? zone.utc_offset : 0
      Time.utc(t.year, t.month, t.day, t.hour, t.min, t.sec, t.usec) + offset
    end

    def local_to_utc(time, dst = nil)
      if (real = _tzinfo_real)
        return dst.nil? ? real.local_to_utc(time) : real.local_to_utc(time, dst)
      end
      zone = ActiveSupport::TimeZone.lookup(@name)
      t = time.respond_to?(:to_time) ? time.to_time : time
      if zone && zone.respond_to?(:local)
        zoned = zone.local(t.year, t.month, t.day, t.hour, t.min, t.sec, t.usec)
        return zoned.respond_to?(:getutc) ? zoned.getutc : Time.at(zoned.to_i, zoned.usec).utc
      end
      offset = zone ? zone.utc_offset : 0
      Time.utc(t.year, t.month, t.day, t.hour, t.min, t.sec, t.usec) - offset
    end

    def period_for_utc(time)
      if (real = _tzinfo_real)
        return real.period_for_utc(time)
      end
      nil
    end

    def period_for_local(time, dst = nil)
      if (real = _tzinfo_real)
        return dst.nil? ? real.period_for_local(time) : real.period_for_local(time, dst)
      end
      nil
    end
  end
end

# ActiveSupport's `DateAndTime::Calculations#next_occurring` / `#prev_occurring`.
module RoundhouseDayOfWeekCalculations
  DAYS_INTO_WEEK = {
    sunday: 0, monday: 1, tuesday: 2, wednesday: 3,
    thursday: 4, friday: 5, saturday: 6
  }.freeze

  def next_occurring(day_of_week)
    target = DAYS_INTO_WEEK.fetch(day_of_week.to_sym)
    delta = (target - wday) % 7
    delta = 7 if delta == 0
    is_a?(::Date) ? self + delta : ActiveSupport.days_since(self, delta)
  end

  def prev_occurring(day_of_week)
    target = DAYS_INTO_WEEK.fetch(day_of_week.to_sym)
    delta = (wday - target) % 7
    delta = 7 if delta == 0
    is_a?(::Date) ? self - delta : ActiveSupport.days_ago(self, delta)
  end
end

::Date.include(RoundhouseDayOfWeekCalculations) unless ::Date.method_defined?(:next_occurring)
::Time.include(RoundhouseDayOfWeekCalculations) unless ::Time.method_defined?(:next_occurring)
if defined?(ActiveSupport::TimeWithZone) && !ActiveSupport::TimeWithZone.method_defined?(:next_occurring)
  ActiveSupport::TimeWithZone.include(RoundhouseDayOfWeekCalculations)
end

module ActiveSupport
  # Prepended, not reopened: the shared `filter_hash` may load after this file.
  module IndifferentParameterFilter
    private

    def filter_hash(params, full_parent_key, original_params)
      filtered = super
      params.is_a?(HashWithIndifferentAccess) ? HashWithIndifferentAccess.new(filtered) : filtered
    end
  end

  class ParameterFilter
    prepend IndifferentParameterFilter
  end

  module Inflector
    class Inflections
      attr_reader :uncountables, :irregulars_s2p, :irregulars_p2s, :acronyms, :singulars, :plurals

      def initialize
        @uncountables = []
        @irregulars_s2p = {}
        @irregulars_p2s = {}
        @acronyms = {}
        @singulars = []
        @plurals = []
      end

      def uncountable(*words)
        words.flatten.each do |w|
          s = w.to_s.downcase
          @uncountables << s unless s.empty? || @uncountables.include?(s)
        end
      end

      def irregular(singular, plural)
        s = singular.to_s.downcase
        p = plural.to_s.downcase
        @uncountables.delete(s)
        @uncountables.delete(p)
        @irregulars_s2p[s] = p
        @irregulars_p2s[p] = s
      end

      def acronym(word)
        @acronyms[word.to_s.downcase] = word.to_s
      end

      def singular(rule, replacement)
        @singulars.unshift([rule, replacement])
      end

      def plural(rule, replacement)
        @plurals.unshift([rule, replacement])
      end

      def uncountable?(word)
        d = word.to_s.downcase
        @uncountables.any? { |u| d == u || d.end_with?("_#{u}") || d.end_with?(" #{u}") }
      end
    end

    @cruby_inflections = {}

    def self.inflections(locale = :en)
      inst = (@cruby_inflections[locale.to_sym] ||= Inflections.new)
      yield inst if block_given?
      inst
    end

    module AppInflectionRules
      def singularize(word, locale = :en)
        s = word.to_s
        return s if s.empty?
        rules = inflections(locale)
        return s if rules.uncountable?(s)
        down = s.downcase
        if (irreg = rules.irregulars_p2s[down])
          return s[0] == s[0].upcase ? irreg.capitalize : irreg
        end
        rules.singulars.each do |rule, rep|
          if rule.is_a?(Regexp) ? s.match?(rule) : s.include?(rule.to_s)
            return s.sub(rule, rep)
          end
        end
        super(s)
      end

      def pluralize(word, locale = :en)
        s = word.to_s
        return s if s.empty?
        rules = inflections(locale)
        return s if rules.uncountable?(s)
        down = s.downcase
        if (irreg = rules.irregulars_s2p[down])
          return s[0] == s[0].upcase ? irreg.capitalize : irreg
        end
        rules.plurals.each do |rule, rep|
          if rule.is_a?(Regexp) ? s.match?(rule) : s.include?(rule.to_s)
            return s.sub(rule, rep)
          end
        end
        super(s)
      end
    end
    singleton_class.prepend(AppInflectionRules) unless singleton_class.ancestors.include?(AppInflectionRules)
  end
end
