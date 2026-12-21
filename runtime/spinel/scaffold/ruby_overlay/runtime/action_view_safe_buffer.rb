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

    # `raw(x)` marks — it must return a SafeString (the shared default
    # returns a plain `to_s`) so the mark survives into helpers that
    # escape their text arguments.
    def self.raw(value)
      SafeString.new(value.to_s)
    end

    # `safe_join` answers a SafeBuffer in Rails, so an `h(...)` of what it
    # joined (a helper's, or a value handed on) leaves the markup alone.
    # The parts are joined as the shared body joins them.
    # Not each part escaped unless html_safe, as Rails does: an app helper's markup reaches here unmarked (the emit
    # drops its `.html_safe`), and would be escaped.
    def self.safe_join(parts, separator = "")
      SafeString.new(parts.join(separator))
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
