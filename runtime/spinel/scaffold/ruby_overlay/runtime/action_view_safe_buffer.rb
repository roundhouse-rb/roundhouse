# frozen_string_literal: true
# Safe-buffer-aware overrides of the shared runtime's escape surface.
#
# Must load AFTER runtime/action_controller (whose require chain pulls
# in the shared runtime/action_view/view_helpers.rb) so these
# definitions win the module reopen — same ordering contract as the
# form_authenticity_token override in action_controller_session.rb.
#
# `html_escape` honoring `html_safe?` is what lets safety cross a VALUE
# boundary the emit-time unwrap can't see. Two live shapes from the
# lobsters byte-parity audit:
#
#   - layout: `link_to_different_page(raw("user&nbsp;<span…>"), path)`
#     — the safe label rides a plain parameter into the shared
#     `link_to`, whose `html_escape(text)` lands here and passes the
#     marked string through, exactly Rails' SafeBuffer behavior.
#   - `<%= hat.to_html_label %>` — an app-MODEL method that builds
#     markup and returns `h.html_safe`; the walker's default
#     `html_escape(<call>.to_s)` wrap stays, and the mark defuses it.
#
# The emit-time unwrap (is_html_safe_call in emit/ruby/library.rs)
# still strips the wrapper for every statically visible producer; this
# override covers the dynamic residue. CRuby-only: strict targets get
# a typed safe-string story when lobsters reaches them.
module ActionView
  module ViewHelpers
    def self.html_escape(s)
      # Not only a String: Rails' `ERB::Util.html_escape` takes `s.to_s` first (a Symbol, an Integer, nil).
      s = s.to_s unless s.is_a?(String)
      return s if s.html_safe?
      # CGI.escapeHTML is the C-accelerated escape — same five entities,
      # byte-identical output incl. &#39; for apostrophe (verified
      # against HTML_ESCAPES, and against the 26-route parity dumps).
      # Rails' own ERB::Util.html_escape rides this same C path; the
      # pure-Ruby gsub form profiled as a visible String#gsub band,
      # though at today's ~137ms/iter baseline the delta is inside
      # run-to-run noise — this is the strictly-better form, not a
      # measured win.
      CGI.escapeHTML(s)
    end

    # CGI.escapeURIComponent is the C-accelerated RFC 3986 percent-encoder
    # Rails' own ERB::Util.url_encode rides (unreserved A-Za-z0-9._~- kept,
    # spaces as %20, uppercase %XX). Replaces the shared runtime's byte-by-byte
    # O(N^2) pure-Ruby loop on CRuby/JRuby. The escaped output is ASCII-only, so
    # tagging it as UTF-8 matches the shared encoder without copying bytes and
    # avoids Encoding::CompatibilityError when appended to UTF-8 markup.
    def self.erb_url_encode(s)
      CGI.escapeURIComponent(s.to_s).force_encoding(Encoding::UTF_8)
    end

    # Single-pass C-regexp replacement for `Journey::Router::Utils.escape_segment`:
    # unreserved bytes plus sub-delims, `:` and `@` stay verbatim, every other
    # byte is percent-encoded as uppercase `%XX`, returning a UTF-8 String.
    ESCAPE_SEGMENT_MAP = (0..255).each_with_object({}) do |b, map|
      unless (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) ||
             b == 45 || b == 46 || b == 95 || b == 126 || b == 33 || b == 36 ||
             (b >= 38 && b <= 44) || b == 58 || b == 59 || b == 61 || b == 64
        map[b.chr.b.freeze] = format("%%%02X", b).freeze
      end
    end.freeze
    ESCAPE_SEGMENT_RE = /[^A-Za-z0-9\-._~!$&'()*+,;=:@]/n.freeze

    def self.escape_segment(s)
      bytes = s.to_s.b
      out = ESCAPE_SEGMENT_RE.match?(bytes) ? bytes.gsub(ESCAPE_SEGMENT_RE, ESCAPE_SEGMENT_MAP) : bytes
      out.force_encoding(Encoding::UTF_8)
    end

    # Rails' `ERB::Util.h` returns a SafeBuffer so appending `h(x)` to a
    # `SafeString` buffer (`s = "".html_safe; s << h("<b>x</b>")`) escapes once,
    # while `html_escape` keeps returning a plain String for static template
    # concatenation.
    def self.h(value)
      out = html_escape(value)
      out.is_a?(SafeString) ? out : SafeString.new(out)
    end

    # `raw(x)` marks — it must return a SafeString (the shared default
    # returns a plain `to_s`) so the mark survives into helpers that
    # escape their text arguments.
    def self.raw(value)
      SafeString.new(value.to_s)
    end

    def self._rh_safe_join_append(out, list, sep, sep_empty, first)
      i = 0
      n = list.length
      while i < n
        part = list[i]
        if part.instance_of?(::SafeString)
          out << sep unless first || sep_empty
          first = false
          out << part
        elsif part.instance_of?(::String)
          out << sep unless first || sep_empty
          first = false
          out << (part.html_safe? ? part : CGI.escapeHTML(part))
        elsif part.nil?
          out << sep unless first || sep_empty
          first = false
        elsif part.is_a?(::Array)
          first = _rh_safe_join_append(out, part, sep, sep_empty, first)
        elsif part.respond_to?(:to_ary) && (ary = part.to_ary)
          first = _rh_safe_join_append(out, ary, sep, sep_empty, first)
        else
          out << sep unless first || sep_empty
          first = false
          s = part.to_s
          out << (s.html_safe? ? s : CGI.escapeHTML(s))
        end
        i += 1
      end
      first
    end
    private_class_method :_rh_safe_join_append

    # `safe_join` answers a SafeBuffer in Rails, each part and the separator escaped unless marked.
    def self.safe_join(parts, separator = "")
      list = parts.is_a?(::Array) ? parts : parts.to_a
      return SafeString.new("") if list.empty?
      sep = if separator.instance_of?(::SafeString)
        separator
      elsif separator.is_a?(::String)
        separator.empty? ? "" : (separator.html_safe? ? separator : CGI.escapeHTML(separator))
      elsif separator.nil?
        ""
      else
        s = separator.to_s
        s.empty? ? "" : (s.html_safe? ? s : CGI.escapeHTML(s))
      end
      out = +""
      _rh_safe_join_append(out, list, sep, sep.empty?, true)
      SafeString.new(out)
    end

    # Rails' `content_for?` is `present?`-based: a slot holding only
    # whitespace counts as UNSET. The block form always deposits the
    # template's newlines, so a guard-suppressed `content_for :subnav
    # do` leaves "\n  " in the slot — the shared `empty?` test then
    # renders an empty <header id="subnav"> Rails wouldn't (seen on
    # /u/:username viewing yourself). Shared runtime keeps the plain
    # `empty?` form; blog never deposits whitespace-only slots.
    def self.content_for?(slot)
      !get_slot(slot).strip.empty?
    end

    # Marked here, not where a helper calls it: a slot nothing filled answers nil.
    class << self
      alias_method :__rh_unmarked_content_for_get, :content_for_get
    end
    def self.content_for_get(slot)
      text = __rh_unmarked_content_for_get(slot)
      text.nil? ? nil : SafeString.new(text)
    end

    # FormTagHelper input builders return SafeBuffer in Rails so dynamic calls
    # (e.g. `<%= send(type, name, value, checked, ...) %>` wrapped in
    # `html_escape(... .to_s)`) render unescaped HTML.
    if singleton_class.method_defined?(:check_box_tag)
      class << self
        alias_method :__rh_raw_check_box_tag, :check_box_tag
      end
      def self.check_box_tag(name, *args)
        SafeString.new(__rh_raw_check_box_tag(name, *args))
      end
    end

    if singleton_class.method_defined?(:radio_button_tag)
      class << self
        alias_method :__rh_raw_radio_button_tag, :radio_button_tag
      end
      def self.radio_button_tag(name, value, *args)
        SafeString.new(__rh_raw_radio_button_tag(name, value, *args))
      end
    end
  end
end

# `ActionText::Content#to_s` is MARKUP, and Rails says so.
#
# Real Action Text renders `to_s` through the `action_text/contents
# /_content` partial, so it comes back as a SafeBuffer; the shared
# runtime returns the bare `@html` String because it has no safe-string
# type to return. That difference is invisible until something escapes
# the value — and campfire's `message_presentation` does exactly that,
# `h(ContentFilters::TextMessagePresentationFilters.apply(message.body
# .body))`. Without the mark the body renders as `&lt;b&gt;3.4.10&lt;
# /b&gt;`: the tags of every formatted message, visible as text.
#
# Here rather than in `runtime/ruby/action_text.rb` because `SafeString`
# is a CRuby-overlay type. A strict target gets its safe-string story
# with the rest of them.
module ActionText
  if const_defined?(:Fragment)
    class Fragment
      # Rails' `ActionText::Fragment#to_html` strips outer whitespace
      # (`source.to_html.strip`).
      def to_html
        to_s.strip
      end
    end
  end

  module ActionTextContentPlainText
    # Rails' `ActionText::PlainTextConversion`: strip trailing newlines from
    # text nodes (so inter-element `\n` between `</p>` and `<ul>` or
    # `<action-text-attachment>` does not double up block spacing), using
    # Nokogiri when available.
    def to_plain_text
      return super unless defined?(::Nokogiri)
      parser = defined?(::Nokogiri::HTML5) ? ::Nokogiri::HTML5 : ::Nokogiri::HTML4
      frag = parser.fragment(@html.to_s)
      ActionText::Content.chomp_newlines(_rh_plain_text_children(frag, []))
    end

    def _rh_plain_text_children(node, list_stack)
      out = +""
      li_index = 0
      node.children.each do |child|
        if child.text?
          out << ActionText::Content.chomp_newlines(child.text)
        elsif child.element?
          name = child.name.downcase
          if name == "script" || name == "style"
            next
          elsif name == "br"
            out << "\n"
          elsif name == ActionText::Attachment.tag_name
            attrs = {}
            child.attribute_nodes.each { |a| attrs[a.name] = a.value }
            out << ActionText::Attachment.new(attrs).to_plain_text
          elsif name == "p" || name == "h1"
            out << ActionText::Content.chomp_newlines(_rh_plain_text_children(child, list_stack)) << "\n\n"
          elsif name == "div"
            out << ActionText::Content.chomp_newlines(_rh_plain_text_children(child, list_stack)) << "\n"
          elsif name == "blockquote"
            out << ActionText::Content.quote_wrap(ActionText::Content.chomp_newlines(_rh_plain_text_children(child, list_stack)) + "\n\n")
          elsif name == "figcaption"
            out << "[" << ActionText::Content.chomp_newlines(_rh_plain_text_children(child, list_stack)) << "]"
          elsif name == "ul" || name == "ol"
            nested = !list_stack.empty?
            list_stack.push(name)
            begin
              inner = ActionText::Content.chomp_newlines(_rh_plain_text_children(child, list_stack))
            ensure
              list_stack.pop
            end
            out << "\n" if nested
            out << inner << "\n\n"
          elsif name == "li"
            li_index += 1
            depth = list_stack.length
            bullet = depth > 0 && list_stack[-1] == "ol" ? "#{li_index}." : "•"
            inner = ActionText::Content.chomp_newlines(_rh_plain_text_children(child, list_stack))
            out << ActionText::Content.indent(depth) << bullet << " " << inner << "\n"
          else
            out << _rh_plain_text_children(child, list_stack)
          end
        end
      end
      out
    end
    private :_rh_plain_text_children
  end

  class Fragment
    # Delegate through `Content#to_plain_text` so Nokogiri-based plain-text
    # conversion (from `ActionTextContentPlainText`) is used consistently
    # whether callers ask `content.to_plain_text` or `fragment.to_plain_text`.
    def to_plain_text
      flush_pending_removals
      cached = @plain_text
      return cached if !cached.nil? && @plain_text_for == @html
      text = Content.new(@html, canonicalize: false).to_plain_text
      @plain_text_for = @html.dup
      @plain_text = text
      text
    end
  end

  class Content
    prepend ActionTextContentPlainText

    def to_html
      @html.to_s.strip
    end

    def to_s
      SafeString.new(rendered_html)
    end

    # `rendered_html` is the shared runtime's: the app's content layout
    # when the tree carries one, else Action Text's own (see
    # runtime/action_text.rb). This file only marks the result safe.

    # …and the other half of the same decision, which is why it sits
    # here rather than anywhere else.
    #
    # Rails splits a value object's two answers: `to_s` RENDERS, and the
    # JSON form is the VALUE. campfire's own webhook test pins the
    # split — the payload it asserts for `message.body.body` is
    # `"First post!"`, unwrapped, on the same content the page renders
    # inside a `<div class="trix-content">`.
    #
    # Without this, `{ body: content }.to_json` reaches the stdlib
    # generator, which has no `to_json` for this class and falls back to
    # `to_s` — so the moment `to_s` started rendering, every webhook
    # payload shipped the wrapper and `WebhookTest#test_payload` stopped
    # matching its own stub. The shared runtime's `as_json` already
    # answers `@html`; this makes the stdlib encoder ask.
    def to_json(*args)
      as_json.to_json(*args)
    end

    # Match ActionText::PlainTextConversion's handling of inter-block formatting
    # newlines (e.g. Commonmarker's `<p>...</p>\n<ul>\n<li>um</li>\n</ul>\n`):
    # skip whitespace-only text nodes containing newlines inside list containers
    # or immediately after a block-closing newline so list items do not gain
    # extra blank lines, while preserving preformatted blocks and memoization.
    if method_defined?(:to_plain_text)
      alias_method :_shared_to_plain_text, :to_plain_text

      def to_plain_text
        return @plain_text unless @plain_text.nil?
        unless @html.include?("\n")
          @plain_text = _shared_to_plain_text
          return @plain_text
        end
        out = +""
        names = []
        starts = []
        list_names = []
        list_counts = []
        skipping = ""
        skip_depth = 0
        pre_depth = 0
        i = 0
        n = @html.length
        while i < n
          c = @html[i, 1].to_s
          if c == "<" && ActionView::ViewHelpers.tag_open_at?(@html, i)
            close = @html[i + 1, 1].to_s == "/"
            name_start = close ? i + 2 : i + 1
            j = Content.tag_end(@html, i)
            j = n if j < 0
            raw = @html[name_start, j - name_start].to_s
            name = Content.tag_name_of(raw)
            void = raw[raw.length - 1, 1].to_s == "/"
            if skipping != ""
              if close && name == skipping
                skip_depth -= 1
                skipping = "" if skip_depth <= 0
              elsif !close && name == skipping
                skip_depth += 1
              end
            elsif name == "script" || name == "style"
              unless close || void
                skipping = name
                skip_depth = 1
              end
            elsif name == "pre"
              if close
                pre_depth -= 1 if pre_depth > 0
              elsif !void
                pre_depth += 1
              end
            elsif name == "br"
              out << "\n"
            elsif name == ActionText::Attachment.tag_name
              unless close
                out << ActionText::Attachment.new(Content.parse_attributes(raw)).to_plain_text
                j = Fragment.element_end(@html, i, j, name, raw) - 1
              end
            elsif Content.scoped_element(name)
              if close
                if !names.empty? && names[-1] == name
                  start = starts.pop
                  names.pop
                  segment = out[start, out.length - start].to_s
                  if name == "ul" || name == "ol"
                    list_names.pop
                    list_counts.pop
                  end
                  out = out[0, start].to_s + Content.close_scoped(name, segment, list_names, list_counts)
                end
              elsif !void
                if name == "li" && !list_counts.empty?
                  list_counts[-1] += 1
                end
                if name == "ul" || name == "ol"
                  list_names << name
                  list_counts << 0
                end
                names << name
                starts << out.length
              end
            end
            i = j + 1
          elsif c == "&"
            stop = Content.entity_end(@html, i)
            if stop > i
              out << Content.decode_entity(@html[i, stop - i + 1].to_s) if skipping == ""
              i = stop + 1
            else
              out << c if skipping == ""
              i += 1
            end
          else
            if skipping == ""
              start = i
              i += 1
              while i < n
                nc = @html[i, 1].to_s
                break if nc == "<" || nc == "&"
                i += 1
              end
              chunk = @html[start, i - start].to_s
              in_list_container = (names[-1] == "ul" || names[-1] == "ol")
              skip_ws = pre_depth == 0 && chunk.include?("\n") && chunk.match?(/\A[ \t\r\n]+\z/) &&
                        (in_list_container || out.end_with?("\n"))
              out << chunk unless skip_ws
            else
              i += 1
            end
          end
        end
        @plain_text = Content.chomp_newlines(out)
      end
    end
  end

  module ContentHelper
    class << self
      attr_writer :allowed_tags, :allowed_attributes
      attr_accessor :scrubber
    end

    def self.allowed_tags
      return @allowed_tags unless @allowed_tags.nil?
      SafeListSanitizer.allowed_tags + [Attachment.tag_name, "figure", "figcaption"] + app_allowed_tags
    end

    def self.allowed_attributes
      return @allowed_attributes unless @allowed_attributes.nil?
      SafeListSanitizer.allowed_attributes + Attachment::ATTRIBUTES + app_allowed_attributes
    end

    def self.sanitize_action_text_content(html)
      if @scrubber && defined?(ActionView::ViewHelpers::RH_SAFE_LIST_SANITIZER)
        ActionView::ViewHelpers::RH_SAFE_LIST_SANITIZER.sanitize(html.to_s, scrubber: @scrubber).to_s
      else
        sanitizer.sanitize(html, tags: allowed_tags, attributes: allowed_attributes)
      end
    end
  end

  class SafeListSanitizer
    if method_defined?(:sanitize)
      alias_method :_shared_sanitize, :sanitize

      def sanitize(html, tags: nil, attributes: nil, scrubber: nil)
        if scrubber && defined?(ActionView::ViewHelpers::RH_SAFE_LIST_SANITIZER)
          return ActionView::ViewHelpers::RH_SAFE_LIST_SANITIZER.sanitize(html.to_s, scrubber: scrubber).to_s
        end
        _shared_sanitize(html, tags: tags, attributes: attributes)
      end
    end
  end
end

module ActionView
  class Base
    # Rails' `render(renderable)` from a view: the object renders itself on this view (a component's `render_in`).
    # Not a partial or a template by name, which no view context here looks up.
    def render(options = {}, args = {}, &block)
      raise NotImplementedError, "roundhouse: render from a view context renders only an object with render_in" unless options.respond_to?(:render_in)

      options.render_in(self, &block)
    end
  end
end
