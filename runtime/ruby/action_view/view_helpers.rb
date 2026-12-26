# frozen_string_literal: true
# View helpers — module functions invoked from Views::* render methods.
#
# Surface tracks what real-blog actually uses (cf. fixtures/real-blog/
# app/views/**/*.html.erb): link_to, button_to, dom_id, the content_for
# slot store, turbo_stream_from, truncate, pluralize (delegated to
# Inflector), plus four form_with macro-inline primitives
# (csrf_token_hidden_input, method_override_input, optional_value_attr,
# escape_or_empty). form_with itself + the FormBuilder class are
# retired: the lowerer macro-expands `<%= form_with ... do |form| ... %>`
# and `form.label`/`form.text_field`/`form.text_area`/`form.submit`
# at lower time into direct HTML accumulation, so no runtime
# FormBuilder dispatch survives in lowered output.
#
# Polymorphic dispatch (e.g., link_to "Edit", @article → article_path)
# is the lowerer's job, not the runtime's. Call sites pass explicit
# paths — `link_to "Edit", RouteHelpers.article_path(article.id)`.
# This keeps the runtime small and free of class-name-keyed dispatch.
module ActionView
  module ViewHelpers
    # ── slot store (content_for / yield) ─────────────────────────────
    #
    # Module-level state. In CRuby this is a single shared hash; in a
    # multi-request server a real implementation would scope this per
    # request. For the spinel-blog specimen (single-threaded by spinel
    # constraint anyway), module state is fine.
    #
    # `ActionView::Slots` (see action_view/slots.rb) is the value
    # object the lowerer migration will thread per-request; the
    # module-level store here remains the call surface during
    # migration so existing transpiled call sites in
    # TS/Crystal/Rust/Go/Spinel keep working.
    @slots = {}
    @broadcast_rendering = false
    @hidden_autocomplete = false

    def self.reset_slots!
      @slots = {}
      # Per-request self-healing for the broadcast-render flag: a render
      # that raised inside `broadcast_render` (which has no `ensure` —
      # see its comment) must not leave a LATER request's forms
      # token-less. Every lane's dispatch entry runs this first.
      @broadcast_rendering = false
    end

    # The DEPOSIT form of `content_for` (its getter pair is
    # `content_for_get`) — and it APPENDS, because that is what Rails
    # does: `content_for(:slot, value)` runs `@view_flow.append` unless
    # the caller passes `flush: true`, and `provide` — what turbo's
    # DriveHelper family calls — is `append!` with no flush option at
    # all.
    #
    # Overwriting cost campfire's rooms/show its `turbo-cache-control`
    # meta: the page wraps `<% content_for :head do %>` around a
    # `<%= turbo_exempts_page_from_preview %>`, so the outer deposit
    # landed on top of the inner one and the directive vanished. Every
    # page that fills one slot from two places had the same hole.
    #
    # The prior value is read into a LOCAL first. Inlining it as
    # `@slots[slot] = get_slot(slot) + value` reads the same store
    # inside its own write, and rust2 transpiles this file to a
    # thread-local `RefCell`: the read's `borrow()` lands inside the
    # write's live `borrow_mut()` and every view render panics with
    # "RefCell already mutably borrowed". Ruby doesn't care; the
    # strict targets do.
    def self.content_for_set(slot, value)
      prior = get_slot(slot)
      @slots[slot] = prior + value
      nil
    end

    def self.content_for_get(slot)
      # `fetch(slot, nil)` (which the Crystal emit lowers to
      # `@@slots[slot]?`) — Ruby Hash#[] returns nil for missing
      # keys, but Crystal's strict Hash#[] raises KeyError. Same
      # cross-target nil-safe pattern used elsewhere.
      @slots.fetch(slot, nil)
    end

    # Rails' `content_for?(:slot)` — has the slot been populated?
    # (Layout conditionals: `<% if content_for? :subnav %>`.)
    # Composed from `get_slot` (missing slot → ""), NOT a local
    # `fetch(slot, nil)` + nil-check: the nilable-local shape broke two
    # strict transpiles (Swift didn't narrow `String?` across `||`;
    # go2 mangled the slots read into an undefined identifier), while
    # get_slot's `|| ""` idiom is already proven on every target.
    def self.content_for?(slot)
      !get_slot(slot).empty?
    end

    def self.get_slot(slot)
      @slots[slot] || ""
    end

    def self.get_yield
      @slots[:__body__] || ""
    end

    def self.set_yield(content)
      @slots[:__body__] = content
      nil
    end
  
    # ── escaping / formatting ────────────────────────────────────────
  
    # Hand-rolled to drop the `cgi` stdlib dependency (which spinel
    # doesn't ship). Matches CGI.escapeHTML semantics: replaces `&`,
    # `<`, `>`, `"`, and `'`. The `'` mapping uses `&#39;` (numeric)
    # rather than `&apos;` (named) — same convention as CGI.escapeHTML
    # in CRuby, so test assertions written against the prior behavior
    # keep passing.
    HTML_ESCAPES = {
      "&" => "&amp;",
      "<" => "&lt;",
      ">" => "&gt;",
      '"' => "&quot;",
      "'" => "&#39;",
    }.freeze
  
    HTML_ESCAPE_PATTERN = /[&<>"']/.freeze
  
    # Monomorphic String. Skip gsub when already safe (ERB::Util).
    # Probe with `include?`, not `match?(re)` — Rust/Python have no
    # portable match? emit.
    #
    # A safe input is answered as a fresh String (`+ ""`). Returning
    # `s` kept the caller's handle; Spinel's share analysis then
    # refused ERB sites that pass `filename.to_s` / `extension` into
    # the escape (campfire's `active_storage/blobs/_blob`, #9258):
    # the same characters can still be appended under another name.
    # The escape's job is text for embedding, not a shared buffer.
    def self.html_escape(s)
      return s + "" unless s.include?("&") || s.include?("<") || s.include?(">") || s.include?("\"") || s.include?("'")
      s.gsub(HTML_ESCAPE_PATTERN, HTML_ESCAPES)
    end

    # Builder's text escape (`XmlBase#_escape`): `&`, `<`, `>` only — a
    # quote stays literal in element text, which is where Builder and
    # HTML part ways. A `.builder` template's runtime text goes through
    # this (`crate::builder`), marked safe so the HTML escape does not
    # run on top of it.
    BUILDER_TEXT_ESCAPES = {
      "&" => "&amp;",
      "<" => "&lt;",
      ">" => "&gt;",
    }.freeze

    BUILDER_TEXT_PATTERN = /[&<>]/.freeze

    def self.builder_text(raw)
      s = builder_xml_chars(raw)
      return s + "" unless s.include?("&") || s.include?("<") || s.include?(">")
      s.gsub(BUILDER_TEXT_PATTERN, BUILDER_TEXT_ESCAPES)
    end

    # Builder 3.3's `XChar.encode` ahead of either escape: a control
    # character XML cannot carry (all but tab, newline and carriage return)
    # is U+FFFD. No `match?` probe first (no portable match? emit, as in
    # html_escape). Not the noncharacters U+FFFE and U+FFFF, which XChar
    # replaces too: a `\u` class is no regex in every target's engine, and
    # a String `gsub` does not transpile.
    BUILDER_CONTROL_PATTERN = /[\x00-\x08\x0B\x0C\x0E-\x1F]/.freeze

    def self.builder_xml_chars(s)
      s.gsub(BUILDER_CONTROL_PATTERN, "\uFFFD")
    end

    # Builder's attribute escape (`_escape_attribute`): the text escape
    # plus `"`, newline and carriage return.
    BUILDER_ATTR_ESCAPES = {
      "&" => "&amp;",
      "<" => "&lt;",
      ">" => "&gt;",
      '"' => "&quot;",
      "\n" => "&#10;",
      "\r" => "&#13;",
    }.freeze

    BUILDER_ATTR_PATTERN = /[&<>"\n\r]/.freeze

    def self.builder_attr(raw)
      s = builder_xml_chars(raw)
      return s + "" unless s.include?("&") || s.include?("<") || s.include?(">") || s.include?("\"") || s.include?("\n") || s.include?("\r")
      s.gsub(BUILDER_ATTR_PATTERN, BUILDER_ATTR_ESCAPES)
    end

    # Rails' `h` — an ALIAS of `html_escape`, not a second escape. One
    # implementation, because the CRuby overlay replaces `html_escape`
    # with an html_safe-aware version and a separately-defined `h` would
    # quietly keep escaping what Rails passes through.
    #
    # `to_s` first, as Rails does: the argument is routinely a value
    # object rather than a String — campfire's `h(ContentFilters
    # ::TextMessagePresentationFilters.apply(message.body.body))` hands
    # it an `ActionText::Content`, whose `to_s` is the markup and is
    # marked safe on the overlay so this call passes it through.
    def self.h(value)
      html_escape(value.to_s)
    end

    # One attribute of a `tag.*` / `content_tag` call whose value is known
    # only at run time, as Rails' `tag_options` renders it: ` key="value"`,
    # escaped, or nothing at all when the value is nil. A call, so the
    # value expression runs once (`lower::view_to_library::attr_parts`,
    # `push_escaped_attr`); an inline `nil?` guard ran it twice. Same
    # shape as `to_query_value`, which the strict targets already compile.
    def self.tag_attr(key, value)
      value.nil? ? "" : " #{key}=\"#{attr_escape(attr_value_text(key, value))}\""
    end

    # A slot's text as an attribute: escaped when it went in, but a block's own markup holds plain quotes.
    def self.slot_attr(key, value)
      value.nil? ? "" : " #{key}=\"#{value.to_s.gsub("\"", "&quot;")}\""
    end

    # The text side of `<%= text || tag %>`, escaped where there is one.
    def self.escaped_or_nil(value)
      value.nil? || value.is_a?(FalseClass) ? nil : html_escape(value.to_s)
    end

    # The same for a value inside a `data:` or `aria:` Hash.
    def self.nested_tag_attr(key, value)
      value.nil? ? "" : " #{key}=\"#{attr_escape(nested_attr_text(key, value))}\""
    end

    # Percent-encoding for a QUERY-STRING VALUE — what Rails' `url_for`
    # applies to the options it turns into a query (`?v=…&size=…`), and
    # what the generated `direct` URL helpers call.
    #
    # Same hand-rolled shape as `html_escape` above and for the same
    # reason: spinel ships no `cgi`, and a gsub-with-hash transpiles to
    # every target while a block-form gsub does not.
    #
    # ONE PASS, deliberately: this runs per generated URL helper call,
    # and campfire's `fresh_user_avatar_path` fires once per message row
    # and per sidebar entry — hundreds of times on a busy room render.
    # A chain of single-character `gsub`s would be that many full scans
    # and intermediate Strings per call.
    #
    # LIMIT, stated because it is invisible at the call site: the table
    # covers ASCII. A non-ASCII value passes through unencoded, where
    # Rails emits per-BYTE escapes (`ä` → `%C3%A4`) — correct for every
    # value the corpus builds (timestamps, integers, tokens), wrong for a
    # UTF-8 one, which needs a byte walk this substitution cannot express.
    # Table + pattern MEASURED against Rails 8.1: `Hash#to_query` runs
    # each value through `CGI.escape`, which keeps only `A-Za-z0-9.-_~`,
    # renders space as `+` (NOT `%20` — that is `ERB::Util.url_encode`,
    # a different helper), and percent-encodes the rest.
    URL_ESCAPES = {
      " " => "+",   "!" => "%21", "\"" => "%22", "#" => "%23",
      "$" => "%24", "%" => "%25", "&" => "%26", "'" => "%27",
      "(" => "%28", ")" => "%29", "*" => "%2A", "+" => "%2B",
      "," => "%2C", "/" => "%2F", ":" => "%3A", ";" => "%3B",
      "<" => "%3C", "=" => "%3D", ">" => "%3E", "?" => "%3F",
      "@" => "%40", "[" => "%5B", "\\" => "%5C", "]" => "%5D",
      "^" => "%5E", "`" => "%60", "{" => "%7B", "|" => "%7C",
      "}" => "%7D", "\r" => "%0D", "\n" => "%0A", "\0" => "%00",
    }.freeze

    URL_ESCAPE_PATTERN = /[\x00\r\n !"\#$%&'()*+,\/:;<=>?@\[\\\]^`{|}]/.freeze

    # ERB::Util.url_encode, a view's `u(x)`: every byte but the unreserved
    # ones (A-Z a-z 0-9 _ . ~ -) as `%XX`, uppercase, so a space is `%20`
    # and a multibyte character is its UTF-8 bytes. Not `url_encode`
    # below, which is CGI.escape (`+` for a space) for query strings.
    # Concat, not `<<`, as in render_attrs: `out << s` lowers as `.add` /
    # write-into-`&str` on Kotlin/C#/Rust/Python/Elixir.
    def self.erb_url_encode(s)
      # Not `b.chr` / `format("%%%02X", b)`, nor a constant table, `bytes.each` or `str[i]`: no strict target answers the first two, Rust reads a constant through a lock, a block's byte as `&mut` and indexes no `str` by an Integer.
      hex = "0123456789ABCDEF"
      printable = " !\"\#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~"
      bytes = s.bytes
      out = ""
      i = 0
      while i < bytes.length
        b = erb_url_byte(bytes, i)
        if (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) ||
           b == 45 || b == 46 || b == 95 || b == 126
          out = out + printable[b - 32, 1].to_s
        else
          out = out + "%" + hex[b / 16, 1].to_s + hex[b % 16, 1].to_s
        end
        i += 1
      end
      out
    end

    # A path param's value in a URL a route helper writes, as Rails'
    # `Journey::Router::Utils.escape_segment`: the unreserved bytes, the
    # sub-delims and `:` `@` as they are, every other byte (`/` too) as
    # `%XX`, so `site_path("a/b")` is `/sites/a%2Fb`. Here rather than on
    # the Router, because a route helper already reaches this module on
    # every target (its query keys go through `url_encode`).
    def self.escape_segment(s)
      hex = "0123456789ABCDEF"
      printable = " !\"\#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~"
      bytes = s.bytes
      out = ""
      i = 0
      while i < bytes.length
        b = erb_url_byte(bytes, i)
        if (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) ||
           b == 45 || b == 46 || b == 95 || b == 126 || b == 33 || b == 36 ||
           (b >= 38 && b <= 44) || b == 58 || b == 59 || b == 61 || b == 64
          out = out + printable[b - 32, 1].to_s
        else
          out = out + "%" + hex[b / 16, 1].to_s + hex[b % 16, 1].to_s
        end
        i += 1
      end
      out
    end

    # Not `bytes[i]` inline, nor `bytes[i] || 0`: the inline read types as Integer | nil, which Elixir refuses arithmetic on, and Rust's Vec<i64> has no `unwrap_or`.
    def self.erb_url_byte(bytes, i)
      raise ArgumentError, "erb_url_byte: index outside the bytes" if i < 0 || i >= bytes.length
      bytes[i]
    end

    # Same include? probe as html_escape (no portable match? emit).
    def self.url_encode(s)
      return s unless needs_url_escape?(s)
      s.gsub(URL_ESCAPE_PATTERN, URL_ESCAPES)
    end

    # `Hash#to_query` — the query string a route helper renders for its
    # leftover options and for an explicit `params:` (activesupport's
    # `core_ext/object/to_query.rb`, in shape): each value renders to
    # ONE string through `to_query_value`, and `&` joins them. Every key
    # and value goes through the SAME `url_encode` (CGI.escape) the
    # named query keys use.
    #
    # THIS FILE RENDERS SCALARS, IN INSERTION ORDER. A value here is
    # `to_s`'d, which is what every target's `query_suffix` did before
    # this existed and what their routers can read back. The rest of
    # Rails' rendering — a Hash as `outer[inner]`, an Array as `key[]`,
    # the strings at each level SORTED — is the bracket grammar the ruby
    # family's router parses (`CgiIo.parse_form_into`) and nobody else's
    # does; `runtime/spinel/hash_to_query.rb` reopens both methods below
    # for the two lanes that can use it. A poly walk over untyped values
    # and an `Array#sort` are not shapes every strict target's emit
    # answers, and this seam keeps them off those trees.
    # A view's `<% cache key do %>` reads and writes its fragment through
    # these two (`lower::view_to_library::walker`, `emit_cached_fragment`):
    # `nil` from the read is a miss, and the write answers what it stored.
    # The non-Ruby targets have no shared cache runtime, so this fallback
    # always misses and lets the rendered fragment recompute. The ruby
    # family and spinel reopen both (runtime/spinel/action_controller_fragment_caching.rb)
    # to go through the controller as Rails' CacheHelper does —
    # `perform_caching`, `combined_fragment_cache_key`, `cache_store`.
    def self.fragment_read(_key)
      nil
    end

    def self.fragment_write(_key, value, _ttl)
      value
    end

    # A `<% cache record do %>` block, keyed as Rails' CacheHelper keys
    # it: `[template, record]`, combined by the controller
    # (`lower::view_to_library::walker`, `emit_cached_fragment`). Here
    # caching is off; the ruby family and spinel reopen both.
    def self.fragment_read_record(_template, _record)
      nil
    end

    def self.fragment_write_record(_template, _record, value, _ttl)
      value
    end

    # A `render collection:, cached: ->(item) { key }` reads and writes
    # each element's fragment through these four
    # (`lower::view_to_library::partial`, `wrap_keyed_cached_collection`).
    # Here caching is off, so the lowering takes its uncached branch;
    # the ruby family and spinel reopen them with the controller's
    # `perform_caching`, `combined_fragment_cache_key` and `cache_store`.
    def self.collection_caching?
      false
    end

    def self.collection_fragment_key(partial, _key)
      partial
    end

    def self.collection_fragment_read(_name)
      nil
    end

    def self.collection_fragment_write(_name, value)
      value
    end

    # Every element's fragment in one lookup, as Rails' collection
    # renderer asks its `collection_cache.read_multi`: the hits in the
    # order of `names`, `nil` for a miss.
    def self.collection_fragment_read_multi(names)
      names.map { |name| ActionView::ViewHelpers.collection_fragment_read(name) }
    end

    # Told once a cached collection has rendered: the partial's template
    # (`app/views/messages/_message.html.erb`) and what the store
    # answered for each element. Rails reports the same facts as its
    # `render_collection.action_view` event; nothing listens here, and
    # the ruby family's test support reports them.
    def self.collection_rendered(_identifier, _hits)
      nil
    end

    # A jbuilder template wrapped in `json.cache! key do … end` reads and
    # writes its JSON through these (`lower::jbuilder_to_library`,
    # `walk_cached_template`). Caching is off here, so the lowering
    # renders the block; the ruby family and spinel reopen them with the
    # controller and Jbuilder's own `_read_fragment_cache` /
    # `_write_fragment_cache`.
    def self.jbuilder_caching?
      false
    end

    def self.jbuilder_cache_key(template, _key)
      template
    end

    def self.jbuilder_fragment_read(_key)
      nil
    end

    def self.jbuilder_fragment_write(_key, value)
      value
    end

    def self.to_query(params)
      to_query_pairs(params, "")
    end

    # Route helper query+fragment suffix (`?a=1#anchor`): extracts `:anchor`
    # into a `#fragment` instead of encoding it as `?anchor=…`. The ruby family
    # reopens this in `hash_to_query.rb` to also handle String `"anchor"` keys
    # and `escape_segment`.
    def self.route_query_suffix(params)
      query = to_route_query(params)
      return "" if query.empty?
      fmt = ""
      anchor = ""
      out = ""
      # Not an Array of the parts joined at the end: Rust pushes a String where it typed the list `&str`, and Elixir has no `pop`.
      query.split("&").each do |part|
        if part.start_with?("format=")
          fmt = part[7, part.length - 7].to_s
        elsif part == "format"
          fmt = ""
        elsif part.start_with?("script_name=") || part == "script_name" ||
              part.start_with?("original_script_name=") || part == "original_script_name"
          # Reserved routing option (ActionDispatch::Routing::RouteSet::RESERVED_OPTIONS); never a query parameter.
        elsif part.start_with?("anchor=")
          anchor = part[7, part.length - 7].to_s
        elsif part == "anchor"
          anchor = ""
        elsif out.empty?
          out = "?" + part
        else
          out = out + "&" + part
        end
      end
      out = "." + fmt + out unless fmt.empty?
      anchor.empty? ? out : out + "#" + anchor
    end

    # `NilClass#to_query` is the bare key, no `=`.
    def self.to_query_value(name, value)
      value.nil? ? url_encode(name) : "#{url_encode(name)}=#{url_encode(value.to_s)}"
    end

    # The scalar rendering is INLINED here rather than a call to
    # `to_query_value`: a Hash `each` block's value is a borrowed
    # reference on the rust emit, and handing it to a by-value untyped
    # parameter does not compile there (`expected Value, found &Value`).
    # Both arms are INTERPOLATIONS, the nil one included: a self-send
    # inside a Hash `each` block is not stamped by the typer, and the
    # decl-site emitters declare `pairs` from what is pushed into it —
    # an interpolation is a String to every one of them. The reopen
    # that renders nesting replaces this method whole.
    def self.to_query_pairs(params, namespace)
      to_query_pairs_impl(params, namespace, false)
    end

    # Route-helper query rendering (`RouteHelpers.query_suffix`): like `to_query`
    # except top-level `nil` entries are omitted, matching Rails' `url_for`
    # (where `loops_path(filter: nil, modelo: "v360")` renders `"?modelo=v360"`
    # rather than `"?filter&modelo=v360"`).
    def self.to_route_query(params)
      to_query_pairs_impl(params, "", true)
    end

    def self.to_query_pairs_impl(params, namespace, omit_nil)
      pairs = []
      params.each do |key, value|
        name = namespace.empty? ? key.to_s : "#{namespace}[#{key.to_s}]"
        if value.nil?
          pairs << "#{url_encode(name)}" unless omit_nil
        else
          pairs << "#{url_encode(name)}=#{url_encode(value.to_s)}"
        end
      end
      pairs.join("&")
    end

    # Attribute-context escape for `button_to ..., params:` hidden inputs:
    # `html_escape` passes `SafeString` (`raw(...)`) through unchanged on CRuby,
    # so always escape double quotes afterwards to prevent attribute breakout.
    def self.button_to_attr_escape(s)
      attr_escape(s)
    end

    # Rails' `tag_option`: the value is escaped, then a double quote is encoded as well, whether or not the value is
    # html-safe. `html_escape` leaves a `raw(...)` value as it is, and written between double quotes a `"` in it
    # would close the attribute and let the rest open another (`title: raw('" onmouseover=alert(1) x="')`).
    def self.attr_escape(s)
      escaped = html_escape(s)
      # Most values hold no quote: they come back as `html_escape` returned them, with no second copy.
      return escaped unless escaped.include?("\"")
      escaped.gsub("\"", "&quot;")
    end

    def self.button_to_params_opt(opts)
      # Not `opts.fetch(:params, nil)`: Rust reads that as an Option the untyped parameter does not take. Not `opts[...]`:
      # Crystal refuses a NamedTuple key it lacks; `to_h` makes it a Hash, as `link_to` reads its options.
      given = opts.to_h
      return "" unless given.key?(:params)
      button_to_params(given[:params])
    end

    # The SECOND url encoding. `URL_ESCAPES` above is `CGI.escape` —
    # FORM encoding, what `Hash#to_query` runs, where a space is `+`. A
    # `mailto:` URI is a URI COMPONENT, which Rails encodes with
    # `ERB::Util.url_encode`: the same table with the space as `%20`.
    # Written out rather than derived from `URL_ESCAPES` because a
    # constant built by `merge` is not a shape the strict emitters
    # lower. The KEY SET is identical, so `URL_ESCAPE_PATTERN` drives
    # both — only the values differ.
    URI_ESCAPES = {
      " " => "%20", "!" => "%21", "\"" => "%22", "#" => "%23",
      "$" => "%24", "%" => "%25", "&" => "%26", "'" => "%27",
      "(" => "%28", ")" => "%29", "*" => "%2A", "+" => "%2B",
      "," => "%2C", "/" => "%2F", ":" => "%3A", ";" => "%3B",
      "<" => "%3C", "=" => "%3D", ">" => "%3E", "?" => "%3F",
      "@" => "%40", "[" => "%5B", "\\" => "%5C", "]" => "%5D",
      "^" => "%5E", "`" => "%60", "{" => "%7B", "|" => "%7C",
      "}" => "%7D", "\r" => "%0D", "\n" => "%0A", "\0" => "%00",
    }.freeze

    # `URL_ESCAPE_PATTERN` minus the `@`, for `mail_to`'s address.
    # Rails spells that encoding `url_encode(addr).gsub("%40", "@")` —
    # a pattern that never matches `@` says the same thing in one pass,
    # and a two-string `gsub` is not a shape the strict emitters lower
    # (C# reads `x.gsub(a, b)` as the regex+table form and emits
    # `"+".Replace(x, …)`, which compiles nowhere).
    MAILTO_ESCAPE_PATTERN = /[ !"\#$%&'()*+,\/:;<=>?\[\\\]^`{|}]/.freeze

    # The URL a view's `<x>_url` route helper answers, given its path.
    # Rails answers it absolute, on the request's scheme and host
    # (`http://www.example.com/articles/1.json`). This universal body
    # answers the PATH: a strict target's view has no request in scope
    # (neither `ActionController::Current` nor `Rails.application`
    # reaches those runtimes), and a path is what a client resolves
    # against the page it came from. The ruby family reopens it in
    # `view_helpers_ext.rb` over the request, so the lanes that know the
    # host render what Rails renders. jbuilder's `json.url
    # article_url(…)` is the caller (`jbuilder_to_library`).
    def self.url_for_path(path)
      path
    end

    # Monomorphic, like `url_encode`.
    def self.url_encode_component(s)
      return s unless needs_url_escape?(s)
      s.gsub(URL_ESCAPE_PATTERN, URI_ESCAPES)
    end

    def self.url_encode_mailto_address(s)
      return s unless needs_mailto_escape?(s)
      s.gsub(MAILTO_ESCAPE_PATTERN, URI_ESCAPES)
    end

    # True when URL_ESCAPE_PATTERN would match. include?, not match?.
    def self.needs_url_escape?(s)
      s.include?(" ") || s.include?("!") || s.include?("\"") || s.include?("#") ||
        s.include?("$") || s.include?("%") || s.include?("&") || s.include?("'") ||
        s.include?("(") || s.include?(")") || s.include?("*") || s.include?("+") ||
        s.include?(",") || s.include?("/") || s.include?(":") || s.include?(";") ||
        s.include?("<") || s.include?("=") || s.include?(">") || s.include?("?") ||
        s.include?("@") || s.include?("[") || s.include?("\\") || s.include?("]") ||
        s.include?("^") || s.include?("`") || s.include?("{") || s.include?("|") ||
        s.include?("}") || s.include?("\r") || s.include?("\n") || s.include?("\0")
    end

    # Like `needs_url_escape?` but without `@` — `MAILTO_ESCAPE_PATTERN`.
    def self.needs_mailto_escape?(s)
      s.include?(" ") || s.include?("!") || s.include?("\"") || s.include?("#") ||
        s.include?("$") || s.include?("%") || s.include?("&") || s.include?("'") ||
        s.include?("(") || s.include?(")") || s.include?("*") || s.include?("+") ||
        s.include?(",") || s.include?("/") || s.include?(":") || s.include?(";") ||
        s.include?("<") || s.include?("=") || s.include?(">") || s.include?("?") ||
        s.include?("[") || s.include?("\\") || s.include?("]") ||
        s.include?("^") || s.include?("`") || s.include?("{") || s.include?("|") ||
        s.include?("}")
    end

    # `separator:` cuts at the last occurrence of `separator` at or
    # before the omission-adjusted cutoff, so a truncated string doesn't
    # split mid-word — ActiveSupport's `String#truncate`
    # (active_support/core_ext/string/filters.rb) algorithm, read off
    # the installed gem and confirmed against Rails 8.1.4's own output
    # (rubys/roundhouse#812). `omission:` alone (no separator) is
    # unchanged from before.
    def self.truncate(s, length: 30, omission: "...", separator: nil)
      return s if s.length <= length
      truncate_cut(s, length, omission, separator)
    end

    def self.truncate_safe(s, length: 30, omission: "...", separator: nil)
      return s if s.length <= length
      html_escape(truncate_cut(s, length, omission, separator))
    end

    # Positional: Go and Rust don't bind keywords in a call one runtime method makes to another.
    def self.truncate_cut(s, length, omission, separator)
      cutoff = length - omission.length
      return omission if cutoff <= 0
      unless separator.nil?
        found = rindex_at_or_before(s, separator, cutoff)
        cutoff = found if found >= 0
      end
      "#{s[0, cutoff]}#{omission}"
    end

    # Not `s.rindex(sub, pos)`, which no strict target's runtime answers, and -1 rather than nil, which Go and C# do not narrow from a local.
    def self.rindex_at_or_before(s, sub, pos)
      i = s.length - sub.length
      i = pos if pos < i
      while i >= 0
        return i if s[i, sub.length] == sub
        i -= 1
      end
      -1
    end

    # Rails 8.1.4's ActionView::TextHelper#word_wrap for positive widths.
    # Wraps at whitespace/newline boundaries and leaves an unbroken word
    # longer than `line_width` intact. Rails' zero/negative-width behavior
    # is inconsistent (RegexpError or nil), so reject those values rather
    # than weakening this helper's String return contract.
    #
    # Portable subset for strict-target emit: no Regexp, no `break`/`next`
    # (TS), no nested `while` (Elixir while→recursion is single-loop only),
    # character access via `s[i, 1]` / `s[i, n]` (Rust), concat with `+`
    # (owned String). Outer scan and break search are explicit recursion.
    def self.word_wrap(text, line_width: 80, break_sequence: "\n")
      raise ArgumentError, "line_width must be positive" if line_width <= 0
      return "" if text.empty?
      word_wrap_finish(
        word_wrap_scan(text, line_width, break_sequence, "", 0, text.length),
        break_sequence
      )
    end

    def self.word_wrap_finish(out, break_sequence)
      bl = break_sequence.length
      if bl > 0 && out.length >= bl && out[out.length - bl, bl] == break_sequence
        out[0, out.length - bl]
      else
        out
      end
    end

    def self.word_wrap_scan(text, line_width, break_sequence, out, i, n)
      return out if i >= n
      if text[i, 1] == "\n"
        word_wrap_scan(text, line_width, break_sequence, out + break_sequence, i + 1, n)
      else
        max_end = i + line_width
        max_end = n if max_end > n
        word_wrap_find_break(text, line_width, break_sequence, out, i, n, i + 1, max_end, -1, -1)
      end
    end

    # Break search: Integer indices stay method params (Elixir `-` / TS
    # scoping). A newline ends the window immediately — Rails'
    # `.{1,N}` never crosses `\n`, so a later space must not replace it.
    def self.word_wrap_find_break(text, line_width, break_sequence, out, i, n, j, max_end, best_j, best_next)
      if j > max_end
        if best_j < 0
          word_wrap_hard(text, line_width, break_sequence, out, i, n)
        else
          word_wrap_scan(
            text,
            line_width,
            break_sequence,
            out + text[i, best_j - i] + break_sequence,
            best_next,
            n
          )
        end
      else
        if j >= n
          word_wrap_find_break(text, line_width, break_sequence, out, i, n, j + 1, max_end, j, n)
        else
          if text[j, 1] == "\n"
            # No temps: TS emit only hoists some assigned locals. Advance
            # one newline; scan re-enters for further `\n`s.
            word_wrap_scan(
              text,
              line_width,
              break_sequence,
              out + text[i, j - i] + break_sequence,
              j + 1,
              n
            )
          else
            if text[j, 1] == " " || text[j, 1] == "\t" || text[j, 1] == "\r" || text[j, 1] == "\f" || text[j, 1] == "\v"
              word_wrap_find_break(
                text,
                line_width,
                break_sequence,
                out,
                i,
                n,
                j + 1,
                max_end,
                j,
                word_wrap_ws_next(text, j, n)
              )
            else
              word_wrap_find_break(text, line_width, break_sequence, out, i, n, j + 1, max_end, best_j, best_next)
            end
          end
        end
      end
    end

    def self.word_wrap_skip_nl(text, r, n)
      return r if r >= n
      return r if text[r, 1] != "\n"
      word_wrap_skip_nl(text, r + 1, n)
    end

    def self.word_wrap_skip_ws(text, k, n)
      return k if k >= n
      w = text[k, 1]
      return k unless w == " " || w == "\t" || w == "\r" || w == "\f" || w == "\v"
      word_wrap_skip_ws(text, k + 1, n)
    end

    # Index after whitespace at `k`, consuming one trailing newline.
    def self.word_wrap_ws_next(text, k, n)
      word_wrap_after_ws(text, word_wrap_skip_ws(text, k, n), n)
    end

    def self.word_wrap_after_ws(text, k2, n)
      return k2 + 1 if k2 < n && text[k2, 1] == "\n"
      k2
    end

    def self.word_wrap_word_end(text, j, n)
      return j if j >= n
      w = text[j, 1]
      return j if w == "\n" || w == " " || w == "\t" || w == "\r" || w == "\f" || w == "\v"
      word_wrap_word_end(text, j + 1, n)
    end

    def self.word_wrap_hard(text, line_width, break_sequence, out, i, n)
      word_wrap_hard_at(
        text,
        line_width,
        break_sequence,
        out,
        i,
        n,
        word_wrap_hard_end(text, i, n)
      )
    end

    def self.word_wrap_hard_end(text, i, n)
      j = word_wrap_word_end(text, i, n)
      return i + 1 if j == i
      j
    end

    def self.word_wrap_hard_at(text, line_width, break_sequence, out, i, n, j)
      out2 = out + text[i, j - i]
      if j < n
        word_wrap_hard_cont(text, line_width, break_sequence, out2, j, n, text[j, 1])
      else
        word_wrap_scan(text, line_width, break_sequence, out2, j, n)
      end
    end

    def self.word_wrap_hard_cont(text, line_width, break_sequence, out2, j, n, w)
      if w == " " || w == "\t" || w == "\r" || w == "\f" || w == "\v"
        word_wrap_scan(
          text,
          line_width,
          break_sequence,
          out2 + break_sequence,
          word_wrap_ws_next(text, j, n),
          n
        )
      else
        if w == "\n"
          word_wrap_scan(text, line_width, break_sequence, out2 + break_sequence, j + 1, n)
        else
          word_wrap_scan(text, line_width, break_sequence, out2, j, n)
        end
      end
    end

    # Rails 8.1.4's TextHelper#simple_format with `sanitize: false`, the
    # one form the lowering passes here (the default runs the HTML
    # sanitizer, which isn't modeled): `\r\n` and `\r` are newlines, two
    # or more newlines end a paragraph, one between two other characters
    # is followed by `<br />`, and each paragraph is `content_tag(
    # wrapper_tag, raw(paragraph), html_options)`, joined by a blank
    # line. A blank text is one empty tag. Measured against actionview
    # 8.1.4. The text is written as it is (Rails' `raw`): the result is
    # html-safe.
    def self.simple_format(text, wrapper_tag, opts = EMPTY_HTML_OPTS)
      return content_tag_html(wrapper_tag, "", opts) if simple_format_blank?(text)
      simple_format_paragraphs(text, wrapper_tag, opts)
    end

    # Rails' `String#blank?`: nothing but `[[:space:]]`, the ASCII
    # whitespace and the Unicode spaces (U+0085, U+00A0, U+1680,
    # U+2000..U+200A, U+2028, U+2029, U+202F, U+205F, U+3000).
    # `text[i, 1]` is `"\r\n"` on a target whose characters are grapheme
    # clusters (Swift), and it is blank too.
    def self.simple_format_blank?(text)
      spaces = " \t\n\v\f\r\u0085\u00A0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200A\u2028\u2029\u202F\u205F\u3000"
      blank = true
      i = 0
      while i < text.length
        if !spaces.include?(text[i, 1]) && text[i, 1] != "\r\n"
          blank = false
        end
        i += 1
      end
      blank
    end

    # One loop, ending in `i += 1` (Elixir): a run of newlines is counted
    # in `nl` and settled at the next other character, and the `\n` of a
    # `\r\n` isn't counted, so no index steps by two. Where characters are
    # grapheme clusters (Swift), a `\r\n` is one `c`, and one newline, even
    # after a `\r`.
    def self.simple_format_paragraphs(text, wrapper_tag, opts)
      out = ""
      para = ""
      nl = 0
      prev = ""
      i = 0
      while i < text.length
        c = text[i, 1]
        if c == "\r" || c == "\n" || c == "\r\n"
          if c == "\r" || c == "\r\n" || prev != "\r"
            nl = nl + 1
          end
        elsif nl == 0
          para = para + c
        elsif nl == 1
          para = para + simple_format_break(para) + c
          nl = 0
        else
          out = simple_format_join(out, content_tag_html(wrapper_tag, para, opts))
          para = c
          nl = 0
        end
        prev = c
        i += 1
      end
      # One trailing newline stays in the paragraph; more end it, and
      # Ruby's `split` drops the empty one after.
      para = para + "\n" if nl == 1
      simple_format_join(out, content_tag_html(wrapper_tag, para, opts))
    end

    # The newline itself, then `<br />` unless it opens the text.
    def self.simple_format_break(para)
      para.empty? ? "\n" : "\n<br />"
    end

    def self.simple_format_join(out, paragraph)
      out.empty? ? paragraph : out + "\n\n" + paragraph
    end

    # ── DOM helpers ──────────────────────────────────────────────────

    # Monomorphic: param typed `ActiveRecord::Base`. Was previously a
    # String|Base union dispatched via `prefix.is_a?(String)`; real-blog
    # only ever calls it with a record, so the String branch is
    # contracted away. Callers needing the explicit-prefix form spell it
    # out directly: `"article_#{id}"`.
    #
    # The per-model class name (`"article"`, `"comment"`) reaches dom_id
    # via `record.dom_prefix` — an instance method synthesized per-model
    # by the lowerer. Replaces the previous `record.class.name.downcase`
    # runtime introspection; the synthesizer knows the model name at
    # transpile time so no compiler has to chase the reflection chain.
    def self.dom_id(record, suffix = nil)
      # Explicit parens on `record.dom_prefix()` — TS emit collapses
      # parens-less zero-arg sends to attr-reader-shaped property access
      # (`record.dom_prefix` returns the function reference, not the
      # string). The synthesized method's AccessorKind doesn't yet
      # thread to the Send-emit; parens are the cheap forcing function.
      # An UNSAVED record has no id to name it by. Rails answers
      # `new_article`; ours would have said `article_0`, because the
      # runtime seeds `@id = 0` as the unsaved sentinel (see
      # `ActiveRecord::Base#initialize`). Branching on `persisted?`
      # rather than on the id is also what `form_with` already does for
      # its action — the sentinel is deliberately never the thing that
      # answers "is this saved".
      # Explicit parens on `persisted?()` for the same reason
      # `dom_prefix()` above carries them: the TS emit collapses a
      # parens-less zero-arg send to attr-reader-shaped property access,
      # so `record.persisted?` rendered `record.is_persisted` — the
      # METHOD, uncalled. `!<function reference>` is always false, so
      # this branch never ran under TypeScript and every record looked
      # persisted. A silent wrong answer, not a crash.
      if !record.persisted?()
        if suffix.nil?
          "new_#{record.dom_prefix()}"
        else
          # MEASURED against Rails 8.1, not assumed: the suffix REPLACES
          # `new` rather than stacking with it. Rails' `dom_id` falls
          # through to `dom_class(record, prefix || NEW)` when there is
          # no id, so `dom_id(Article.new, :comments_count)` is
          # `comments_count_article` — not `comments_count_new_article`,
          # which is what this branch said before the oracle run.
          "#{suffix}_#{record.dom_prefix()}"
        end
      elsif suffix.nil?
        # `dom_id(article)` -> "article_3". `dom_record_key()`, not
        # `record.id`: Rails derives the identity half from
        # `record.to_key.join("_")`, which a model may override —
        # campfire's `Message#to_key` answers `[client_message_id]`,
        # and matching that is what lets Turbo's append REPLACE the
        # sender's optimistic echo (same dom id) instead of standing a
        # duplicate row beside it. The lowerer synthesizes the method
        # per model (`push_dom_record_key_method`): `@id.to_s` by
        # default, the model's own `to_key.join("_")` when it defines
        # one. Parens for the same TS-emit reason as `dom_prefix()`.
        "#{record.dom_prefix()}_#{record.dom_record_key()}"
      else
        # `dom_id(article, :comments_count)` -> "comments_count_article_3"
        # (Rails order: suffix BEFORE model name in the resulting id.)
        "#{suffix}_#{record.dom_prefix()}_#{record.dom_record_key()}"
      end
    end
  
    # Rails' `dom_class(record, prefix = nil)`: the model's singular
    # (`dom_prefix()`), with the prefix joined ahead of it by `_`. The same
    # `dom_prefix()` that `dom_id` composes from, so the two cannot drift.
    def self.dom_class(record, prefix = nil)
      if prefix.nil?
        record.dom_prefix()
      else
        "#{prefix}_#{record.dom_prefix()}"
      end
    end

    # ── HTML element helpers ─────────────────────────────────────────

    # Frozen empty default so no-opts helpers do not allocate a Hash.
    # Methods that delete keys dup first.
    EMPTY_HTML_OPTS = {}.freeze

    # Rails' `url_for(:back)` (`link_to "Back", :back`): a step back in the history, what Rails answers for a request
    # with no referrer. A strict target's view has no request in scope (see `url_for_path`); the ruby family reopens
    # it in `view_helpers_ext.rb` over the request's referrer.
    def self.back_url
      "javascript:history.back()"
    end

    def self.link_to(text, href, opts = EMPTY_HTML_OPTS)
      # `opts.to_h` is a no-op on Ruby Hash and NamedTuple→Hash on
      # Crystal. Do not gate `opts.is_a?(Hash)`: Rust emit maps that
      # to `HashMap#is_object`, which does not exist.
      #
      # Html options first, href last (Rails). An explicit `href:` in
      # opts wins. Append href as text: merging `{ href: … }` in
      # argument position types as a NamedTuple / `[String: String]`
      # on strict targets.
      given = opts.to_h
      attrs = render_attrs(given)
      attrs = attrs + " href=\"" + html_escape(href) + "\"" unless given.key?(:href)
      "<a#{attrs}>#{html_escape(text)}</a>"
    end

    # Rails' `link_to_if(condition, name, url, html_options)`: the link
    # when the condition holds, the escaped name alone otherwise (the
    # block form, which renders something else in the else case, is not
    # modelled — no caller in the corpus passes one). campfire's
    # link-preview partial links a title only when the preview kept an
    # href, which its `web_url` drops for anything that is not a web URL
    # on another host.
    def self.link_to_if(condition, text, href, opts = EMPTY_HTML_OPTS)
      return link_to(text, href, opts) if condition
      html_escape(text.to_s)
    end

    # Rails' `mail_to` — a `mailto:` anchor. `mail_to(addr)` labels the
    # link with the address itself; `mail_to(addr, name)` labels it with
    # `name`. campfire's user page renders the bare form.
    #
    # MEASURED against Rails 8.1, not assumed:
    #  * the address in the href is url-encoded with `%40` put back as
    #    `@` (`a<b>@x.com` -> `mailto:a%3Cb%3E@x.com`);
    #  * the LABEL is the RAW address html-escaped, not that encoding;
    #  * `cc:`/`bcc:`/`body:`/`subject:`/`reply_to:` are LIFTED OUT of
    #    the html options into the href's query string, IN THAT ORDER,
    #    and `reply_to` becomes the `reply-to` mail header. Leaving them
    #    in would render `subject="…"` as an attribute on the `<a>` —
    #    the silent kind of wrong, so the lift is not optional.
    #
    # Both encodings are `ERB::Util.url_encode`, NOT the `CGI.escape`
    # that `url_encode` above does — see `URI_ESCAPES` for the one
    # character the two disagree on.
    # One mail header appended to a `mailto:` query string. Monomorphic
    # — three Strings in, one out: the CALLER does the nil test, so the
    # gradual `opts` value never crosses a call boundary. That is not
    # style. `opts.fetch(:cc, nil)` types as `Option<Value>` in Rust,
    # which is fine bound to a local and tested with `.nil?` (what
    # `button_to` beside it does) and an E0308 the moment it is passed
    # to a parameter declared `untyped`.
    def self.mail_query_append(query, header, value)
      separator = query.empty? ? "?" : "&"
      "#{query}#{separator}#{header}=#{url_encode_component(value)}"
    end

    # `name` defaults to `""`, not `nil`, and an EMPTY name falls back
    # to the address — which is Rails' own rule (`name.presence ||
    # email_address`), and monomorphic where a `String?` would make the
    # label a union the strict targets each narrow differently.
    #
    # The five headers are unrolled rather than walked over a constant
    # list because a `next` inside an `each` is not a shape the Rust
    # emitter lowers, and the `delete`s are separate statements because
    # a `delete` USED AS A VALUE types as `Option<Value>` there too.
    def self.mail_to(email, name = "", opts = EMPTY_HTML_OPTS)
      cc = opts.fetch(:cc, nil)
      bcc = opts.fetch(:bcc, nil)
      body = opts.fetch(:body, nil)
      subject = opts.fetch(:subject, nil)
      reply_to = opts.fetch(:reply_to, nil)
      query = ""
      query = mail_query_append(query, "cc", cc.to_s) unless cc.nil?
      query = mail_query_append(query, "bcc", bcc.to_s) unless bcc.nil?
      query = mail_query_append(query, "body", body.to_s) unless body.nil?
      query = mail_query_append(query, "subject", subject.to_s) unless subject.nil?
      query = mail_query_append(query, "reply-to", reply_to.to_s) unless reply_to.nil?
      html_opts = opts.to_h.dup
      html_opts.delete(:cc)
      html_opts.delete(:bcc)
      html_opts.delete(:body)
      html_opts.delete(:subject)
      html_opts.delete(:reply_to)
      href = "mailto:#{url_encode_mailto_address(email)}#{query}"
      attrs = render_attrs({ href: href }.merge(html_opts))
      label = name.empty? ? email : name
      "<a#{attrs}>#{html_escape(label)}</a>"
    end

    # `link_to raw("Page 2 &gt;&gt;"), url` — the html_safe-text form.
    # There's no safe-buffer type in the transpiled runtime, so the
    # Ruby emit path rewrites `link_to(raw(x), ...)` (and a tag helper's or
    # an app helper's element) to this variant, which skips the label escape
    # Rails would skip for a safe buffer. Attributes as `link_to` writes them.
    def self.link_to_raw(text, href, opts = EMPTY_HTML_OPTS)
      given = opts.to_h
      attrs = render_attrs(given)
      attrs = attrs + " href=\"" + html_escape(href) + "\"" unless given.key?(:href)
      "<a#{attrs}>#{text}</a>"
    end

    # Rails' `raw` marks a string html_safe; with no safe-buffer type
    # the value passes through (escape-exemption is decided at the
    # call-site rewrite layer — see `link_to_raw` and the emit-path
    # html_escape unwrap). `to_s` matches Rails: `raw(nil)` renders "".
    def self.raw(value)
      value.to_s
    end

    # Rails' `safe_join` concatenates an array of fragments, escaping
    # each one that is not already html_safe. With no safe-buffer type
    # the parts arrive already-rendered (every producer in an emitted
    # tree is a lowered tag expansion), so this is the join Rails does
    # and nothing else — MEASURED: `safe_join(["<a>", "<b>"])` is
    # `<a><b>`, an empty separator, not a space.
    def self.safe_join(parts, separator = "")
      parts.join(separator)
    end
  
    def self.button_to(text, href, opts = EMPTY_HTML_OPTS)
      button_to_raw(html_escape(text), href, opts)
    end

    # `button_to` with its label already escaped as Rails would (the
    # lowering's label, which keeps a safe buffer as it is): written as it
    # is, as `link_to_raw` writes its own.
    def self.button_to_raw(text, href, opts = EMPTY_HTML_OPTS)
      # Use `.fetch(k, nil)` instead of bare `opts[:k]`: Ruby's Hash#[]
      # returns nil for missing keys, but Crystal's strict Hash#[]
      # raises KeyError. fetch-with-default produces nil-on-missing in
      # both. Same Ruby semantics, target-portable shape.
      method = opts.fetch(:method, nil)
      form_class = opts.fetch(:form_class, nil)
      # `opts.to_h.dup` rather than `opts.dup`: kwargs call sites
      # (`button_to "X", "/y", method: :delete`) lift to NamedTuple
      # in Crystal; NamedTuple has `dup` (no-op since immutable) but
      # no `delete`. Convert to Hash first.
      inner_opts = opts.to_h.dup
      inner_opts.delete(:method)
      inner_opts.delete(:form_class)
      inner_opts.delete(:params)
      # Rails' `button_to` defaults the form class to `button_to` when
      # the caller doesn't pass one, and writes `class`, `method`,
      # `action` in that order (its `form_options`). Written as text, as
      # `button_to_html` writes it: Swift, Rust and Go walk a Hash in key
      # order, which would put `action` first.
      # `.to_s` narrows the `opts[k]` union (Hash/Symbol/String/...)
      # to String for strict-typed targets. Ruby `String#to_s` is a no-op;
      # `||` short-circuits before `.to_s` runs on a real String value.
      form_class_text = (form_class || "button_to").to_s
      method_text = method.nil? ? "post" : method.to_s
      # Rails' GET form carries neither a method override nor the token, as `button_to_html` writes it.
      form_method = method_text == "get" ? "get" : "post"
      button_attrs = render_attrs({ type: "submit" }.merge(inner_opts))
      # Rails appends a CSRF authenticity_token hidden input AFTER the
      # button; value via form_authenticity_token like the other csrf
      # emitters. Keeps the element in the DOM tree at the same
      # position Rails puts it.
      # Through the one choke point, so the broadcast-render omission
      # above covers button_to forms too.
      auth_token_input = form_method == "get" ? "" : csrf_token_hidden_input_for(href.to_s, method_text)
      params_inputs = button_to_params_opt(opts)
      %(<form class="#{html_escape(form_class_text)}" method="#{form_method}" action="#{html_escape(href)}">#{method_override_input(method_text)}<button#{button_attrs}>#{text}</button>#{auth_token_input}#{params_inputs}</form>)
    end

    # ── Asset / meta tag helpers (stubs for now) ─────────────────────
    # Full implementations require an asset manifest + importmap config.
    # The shapes here match what the layout consumes; iteration ≥3 will
    # fill them in when the Phase-1 lowerer surfaces the asset metadata.
  
    # Two `<meta>` tags joined by `\n`, matching Rails' tag-helper output
    # shape — Rails renders them on separate lines with the second tag's
    # leading indent stripped. Compare drops both metas via ignore rule;
    # the inter-element newline survives the drop and contributes to the
    # merged whitespace text content. (Without the newline, head-content
    # diff appears against Rails for purely formatting reasons.) The
    # `authenticity_token` value is the form-field name; the token value
    # is empty here because spinel-blog doesn't sign sessions.
    def self.csrf_meta_tags
      return "" if ActionController.forgery_switched_off
      %(<meta name="csrf-param" content="authenticity_token" />\n<meta name="csrf-token" content="#{html_escape(form_authenticity_token)}" />)
    end

    # The per-request CSRF token every csrf-emitting helper
    # (csrf_meta_tags / csrf_token_hidden_input / button_to) reads.
    # Session-backed and lazy: a page with no form does not grow a
    # session. Empty when no controller is parked (unit helpers, or a
    # target whose dispatcher does not assign Current.controller).
    def self.form_authenticity_token
      ActionController.masked_authenticity_token
    end

    # Rails' `form_authenticity_token(form_options: { action:, method: })`: the token of the form that posts to
    # `action` with `method`, which passes only there (per-form CSRF tokens, on since `load_defaults` 5.0). A form
    # with no action carries the page's token, as Rails gives one.
    def self.form_authenticity_token_for(action, method)
      return form_authenticity_token if action.empty?
      # A `method: :get` form here still posts (its markup is method="post" with no override), so its token is POST's.
      # Not the conditional as the argument: the strict targets pass an `if` expression's String where the call takes a borrow.
      token_method = method.downcase == "get" ? "post" : method
      ActionController.masked_authenticity_token_for(action, token_method)
    end
  
    # Empty when no policy is configured. The ruby family reopens this
    # in `view_helpers_ext.rb` and emits the meta tag Rails'
    # `csp_meta_tag` emits once `Rails.application.content_security_policy`
    # is set (the object a request duplicates). Strict targets have no
    # request in a view helper, so they stay empty — the same split as
    # `url_for_path`.
    def self.csp_meta_tag
      ""
    end

    # Not `Rails.application`'s nonce here: a strict target has no `Rails` in a view helper, so its tags carry none;
    # the ruby family reopens this in `view_helpers_ext.rb`, as `csp_meta_tag`.
    def self.content_security_policy_nonce
      nil
    end
  
    def self.stylesheet_link_tag(name, opts = EMPTY_HTML_OPTS)
      href = stylesheet_href(name.to_s)
      given = opts.to_h
      # Rel, href, then the options, as Rails writes them. Not through
      # `render_attrs`, whose Hash iteration Swift sorts by key (its
      # Dictionary keeps no order), which would put href first. An option
      # that replaces either attribute takes the merge, as Rails' does.
      if given.key?(:rel) || given.key?(:href)
        attrs = render_attrs({ rel: "stylesheet", href: href }.merge(given))
        return "<link#{attrs} />"
      end
      "<link rel=\"stylesheet\" href=\"#{html_escape(href)}\"#{render_attrs(given)} />"
    end

    def self.favicon_link_tag(source = "favicon.ico", opts = EMPTY_HTML_OPTS)
      skip_str = opts.fetch(:skip_pipeline, "").to_s
      skip = !skip_str.empty? && skip_str != "false"
      given = opts.to_h.dup
      given.delete(:skip_pipeline)
      src = source.to_s
      href = if skip
        src.start_with?("/") || src.include?("://") ? src : "/images/#{src}"
      else
        image_path(src)
      end
      if given.key?(:rel) || given.key?(:type) || given.key?(:href)
        attrs = render_attrs({ rel: "icon", type: "image/x-icon", href: href }.merge(given))
        return "<link#{attrs} />"
      end
      "<link rel=\"icon\" type=\"image/x-icon\" href=\"#{html_escape(href)}\"#{render_attrs(given)} />"
    end

    # Rails 8.1.4's `path_to_stylesheet` (actionview `asset_path`, type
    # :stylesheet): a blank source is ""; a URL (`scheme://`, `//`, `cid:`,
    # `data:`) as given; otherwise `.css` unless the name already ends in it,
    # then the pipeline unless the path is absolute, with a `?…`/`#…` tail
    # kept at the end. String ops only: no portable Regexp.
    def self.stylesheet_href(source)
      asset_href(source, ".css")
    end

    def self.asset_href(source, ext)
      return "" if blank_source?(source)
      return source if asset_url?(source)
      cut = first_char_index(source, "?")
      fragment = first_char_index(source, "#")
      # Two flat statements, not `a && (b || c)` (Crystal's and Go's emits
      # drop those parentheses) nor a nested modifier `if` (Python's emit
      # writes it on one line).
      cut = fragment if fragment >= 0 && cut < 0
      cut = fragment if fragment >= 0 && fragment < cut
      # Rails splits a tail of at least one character after the mark.
      cut = source.length if cut < 0 || cut == source.length - 1
      path = source[0, cut]
      tail = source[cut, source.length - cut]
      path = path + ext unless asset_extname?(path, ext)
      path = digested_asset_path(path) unless path.start_with?("/")
      path + tail
    end

    # Rails' asset `URI_REGEXP`: `[-a-z]+://` (any case), `cid:`, `data:`, `//`.
    def self.asset_url?(source)
      return true if source.start_with?("//")
      lower = source.downcase
      return true if lower.start_with?("cid:") || lower.start_with?("data:")
      i = scheme_letter_count(lower)
      i > 0 && lower[i, 3] == "://"
    end

    # Rails' `String#blank?`: empty, or every character `[[:space:]]`.
    def self.blank_source?(s)
      i = 0
      while i < s.length
        return false unless " \t\n\u000b\u000c\r\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000".include?(s[i, 1])
        i += 1
      end
      true
    end

    # How many of `s`'s first characters are `-` or `a`-`z`. Its own
    # method, a counter loop at the top, as Elixir's loop lowering takes it.
    def self.scheme_letter_count(s)
      i = 0
      while i < s.length
        return i unless "-abcdefghijklmnopqrstuvwxyz".include?(s[i, 1])
        i += 1
      end
      s.length
    end

    # `File.extname(path) == ext`: the last segment ends in `ext` after
    # a name (`.css` alone has no extname).
    def self.asset_extname?(path, ext)
      slash = -1
      i = 0
      while i < path.length
        slash = i if path[i, 1] == "/"
        i += 1
      end
      base = path[slash + 1, path.length - slash - 1]
      base.length > ext.length && base.end_with?(ext)
    end

    # The index of the first `ch` in `s`, or -1.
    def self.first_char_index(s, ch)
      i = 0
      while i < s.length
        return i if s[i, 1] == ch
        i += 1
      end
      -1
    end

    # `<script src>` include for a JS source, its path as
    # `stylesheet_href`'s with `.js`. Rails takes a Symbol source
    # too, and a value can hold one, so the source becomes a String here.
    def self.javascript_include_tag(source, opts = EMPTY_HTML_OPTS)
      attrs = render_attrs({ src: asset_href(source.to_s, ".js") }.merge(opts.to_h))
      "<script#{attrs}></script>"
    end

    # `javascript_tag(content, html_options)`: an inline script, the content in the CDATA section Rails wraps it in.
    # The content is not escaped; a `]]>` in it is split so it cannot close the section early. The block form is not
    # carried.
    def self.javascript_tag(content, opts = EMPTY_HTML_OPTS)
      body = content.to_s.gsub("]]>", "]]]]><![CDATA[>")
      # Rails' `nonce: true` is the request's nonce, and `nonce: false` no attribute, not the words.
      # Not an if/elsif: Rust's branches disagree on `delete`'s value, and a nil written in its place has no type.
      given = opts.to_h.dup
      if given.key?(:nonce)
        # Not `fetch(:nonce, nil)`: Rust reads that as an Option, which the Boolean tests do not take.
        nonce = given[:nonce]
        # Not the `delete` last: Rust reads the block's value from it, an Option the bare `if` does not answer.
        given.delete(:nonce) if nonce.is_a?(FalseClass)
        given[:nonce] = content_security_policy_nonce if nonce.is_a?(TrueClass)
      end
      attrs = render_attrs(given)
      "<script#{attrs}>\n//<![CDATA[\n#{body}\n//]]>\n</script>"
    end

    # Asset path for an image source. `skip_pipeline: true` (and any
    # already-absolute or protocol-relative source) returns the source
    # verbatim, since neither belongs to the emitted logical-asset table.
    def self.image_path(source, skip_pipeline: false)
      return source if skip_pipeline
      return source if source.start_with?("/")
      return source if source.include?("://")
      digested_asset_path(source)
    end

    # `asset_path` — the GENERAL one. In Rails `image_path` is
    # `asset_path(source, type: :image)`; Propshaft uses a logical name
    # independent of the asset type.
    #
    # campfire reaches it for the /sounds/*.mp3 a `/play` message
    # renders — `asset_path(sound.asset_path)` inside
    # `MessagesHelper#message_sound_presentation`, where the argument is
    # the sound's own file name and not an image at all.
    def self.asset_path(source, skip_pipeline: false)
      return source if skip_pipeline
      return source if source.start_with?("/")
      return source if source.include?("://")
      digested_asset_path(source)
    end

    def self.digested_asset_path(source)
      "/assets/#{source}"
    end

    # `url_for` STRING case — identity passthrough (Rails: a String
    # url_for argument is already a URL). Record arguments resolve at
    # COMPILE time (route_helperize's model-gated lowering emits the
    # persisted?/path-helper form), so the typed runtime only ever
    # sees strings; the CRuby overlay shadows this with its
    # polymorphic `is_a?` version for any residual dynamic site.
    def self.url_for(target)
      target
    end


    # `image_url` — Rails' absolute-URL variant of `image_path`. With no
    # asset host configured (the benchmark shape) Rails emits the same
    # path `image_path` produces, so this mirrors it. Inlined rather
    # than delegating: forwarding `skip_pipeline:` would transpile to a
    # positional Map on strict targets (the kwarg-forwarding trap).
    def self.image_url(source, skip_pipeline: false)
      return source if skip_pipeline
      return source if source.start_with?("/")
      return source if source.include?("://")
      digested_asset_path(source)
    end

    # `asset_url` — `asset_path` with the host Rails prefixes when one is
    # configured. Neither a request nor `config.asset_host` reaches a
    # module function, so it answers the same path (the `image_url`
    # posture), digested where the tree has a Propshaft manifest; apps
    # that set `skip_pipeline: true` (an icon model's `url`) hand in the
    # `/assets/...` path themselves. `data:` and `cid:` sources pass
    # through, as Rails' URI_REGEXP lets them.
    def self.asset_url(source, skip_pipeline: false)
      return source if skip_pipeline
      return source if source.start_with?("/")
      return source if source.include?("://")
      # Rails' URI_REGEXP is case-insensitive: `DATA:` and `CID:` pass too.
      scheme = source.downcase
      return source if scheme.start_with?("data:") || scheme.start_with?("cid:")
      url = digested_asset_path(source)
      url
    end

    # `path_to_javascript "application"` → the asset path for a JS source.
    # Rails appends the `.js` extension when the source carries none, then
    # prefixes the asset path (undigested here, per the `image_path` note —
    # lobsters has no manifest). Absolute paths and URLs pass verbatim.
    # `javascript_path` is the same helper under its non-`path_to_` name.
    def self.path_to_javascript(source, skip_pipeline: false)
      return source if skip_pipeline
      return source if source.start_with?("/")
      return source if source.include?("://")
      name = source.include?(".") ? source : "#{source}.js"
      digested_asset_path(name)
    end

    # Alias of `path_to_javascript`. Inlined rather than delegating, so no
    # keyword argument is forwarded — a `skip_pipeline: skip_pipeline` call
    # transpiles to a positional `Map` on strict targets (kotlin/swift),
    # which mismatches the `Boolean` parameter.
    def self.javascript_path(source, skip_pipeline: false)
      return source if skip_pipeline
      return source if source.start_with?("/")
      return source if source.include?("://")
      name = source.include?(".") ? source : "#{source}.js"
      digested_asset_path(name)
    end

    # `<img>` tag for a source path + attribute opts. The source flows
    # through `image_path` (verbatim for absolute/skip-pipeline avatars),
    # alongside the caller's attrs (srcset/class/alt/...).
    #
    # `size:` is EXPANDED, not passed through. Rails turns `size: "16x16"`
    # into `width="16" height="16"`, and a bare `size: "16"` into a square,
    # so merging it verbatim ships a `size=` attribute that no browser
    # reads and no Rails render contains. Attribute order mirrors Rails'
    # own assembly — caller opts, then src, then width/height last.
    #
    # Built as a fresh hash rather than merge-then-delete: the typed
    # runtime has no untyped-hash mutation, and the strict targets have no
    # destructuring, so the split lands through explicit indexing rather
    # than `w, h = size.split("x")`.
    def self.image_tag(source, opts = EMPTY_HTML_OPTS)
      attrs = {}
      size = nil
      opts.to_h.each do |k, v|
        if k == :size
          size = v
        else
          attrs[k] = v
        end
      end
      attrs[:src] = image_path(source)
      if !size.nil?
        parts = size.to_s.split("x")
        attrs[:width] = parts[0]
        attrs[:height] = parts.length > 1 ? parts[1] : parts[0]
      end
      "<img#{render_attrs(attrs)} />"
    end

    # `image_tag(src, <literal options>)` whose src is known only per call
    # (a sidebar's avatars): the lowering (`hoist_constants`) keeps the tag
    # around the src in two constants, built once with these two, and
    # writes per call only the src, between them (`image_tag_around`).
    # Both halves are `image_tag`'s own answer for a src that marks the
    # cut, so the attribute order (a `src:` option keeps its place, `size:`
    # overwrites a given `width:`) and every option's escape are its own.
    # The mark is an absolute path, which `image_path` and the escape leave
    # as it is; the lowering refuses options that spell it. Right while
    # `image_tag` writes the source in its `src` attribute alone (an `alt`
    # made from the file name would need the whole call again):
    # `tests/view_helpers_cruby.rs` compares the two for every option kind.
    IMAGE_TAG_SRC_MARK = "/roundhouse-image-tag-src"

    def self.image_tag_head(opts)
      parts = image_tag(IMAGE_TAG_SRC_MARK, opts).split(IMAGE_TAG_SRC_MARK)
      parts[0]
    end

    def self.image_tag_tail(opts)
      parts = image_tag(IMAGE_TAG_SRC_MARK, opts).split(IMAGE_TAG_SRC_MARK)
      parts[1]
    end

    # The src as `render_attrs` writes it inside `image_tag`.
    def self.image_tag_around(head, source, tail)
      "#{head}#{attr_escape(attr_value_text("src", image_path(source)))}#{tail}"
    end

    # `content_tag :span, text, title: "..."` → `<span title="...">text</span>`.
    # Content is escaped (Rails escapes unless the caller passes an
    # html_safe buffer; lowered call sites pass plain strings). Attrs
    # flow through `render_attrs` like the other tag helpers. The
    # content default is nil, NOT "" — `content` is untyped, which
    # lands as C# `object`, and C# rejects any non-null default on a
    # reference-typed parameter (CS1763); `to_s` maps nil → "".
    # Rails' legacy `tag(name, options, open, escape)` (TagHelper#tag given a name): one empty element, left open when
    # `open` is true. What an app helper's `def tag(…) = super` reaches. Not `escape: false`: attribute values are always
    # escaped here, which only a caller passing raw markup in an attribute would notice.
    def self.tag(name, opts = EMPTY_HTML_OPTS, open = false, escape = true)
      n = content_tag_name(name.to_s)
      close = open ? ">" : " />"
      # Not `opts.to_h` alone: Swift and Kotlin have no `to_h` on a Hash that may be nil.
      return "<#{n}#{close}" if opts.nil?
      "<#{n}#{render_attrs(opts.to_h)}#{close}"
    end

    def self.content_tag(name, content = nil, opts = EMPTY_HTML_OPTS)
      n = content_tag_name(name.to_s)
      "<#{n}#{render_attrs(opts.to_h)}>#{content_tag_pre(n)}#{html_escape(content.to_s)}</#{n}>"
    end

    # `content_tag(name[, opts]) do … end` in a template: the block's
    # captured markup, already escaped, is the content (Rails'
    # `capture`), so it is written as it is.
    def self.content_tag_html(name, html, opts = EMPTY_HTML_OPTS)
      n = content_tag_name(name.to_s)
      "<#{n}#{render_attrs(opts.to_h)}>#{content_tag_pre(n)}#{html}</#{n}>"
    end

    # `button_to url, opts do … end` whose options are computed (a `**opts` merge chain): Rails' form around a submit
    # button that holds the block's captured markup, `method:` and `form_class:` read out of the options as the
    # compile-time spelling reads them (`view_to_library::helpers::button_to_wrapper_markup`).
    def self.button_to_html(url, html, opts = EMPTY_HTML_OPTS)
      # Not a `reject` block: the strict targets emit none for a runtime Hash. `button_to`'s portable spelling.
      method = opts.fetch(:method, "post").to_s
      form_class = opts.fetch(:form_class, "button_to").to_s
      attrs = opts.to_h.dup
      attrs.delete(:method)
      attrs.delete(:form_class)
      attrs.delete(:params)
      # Rails' GET form carries neither a method override nor the token.
      form_method = method == "get" ? "get" : "post"
      token = method == "get" ? "" : csrf_token_hidden_input_for(url.to_s, method)
      params_inputs = button_to_params_opt(opts)
      "<form class=\"#{html_escape(form_class)}\" method=\"#{form_method}\" action=\"#{html_escape(url.to_s)}\">#{method_override_input(method)}<button type=\"submit\"#{render_attrs(attrs)}>#{html}</button>#{token}#{params_inputs}</form>"
    end

    # Rails' `ensure_valid_html5_tag_name` (`/\A[a-zA-Z][^\s\/>]*\z/`):
    # a letter, then no whitespace, `/` or `>`, else ArgumentError, so a
    # dynamic name never writes past the tag. Bytes, not the Regexp (no
    # portable match?).
    def self.content_tag_name(name)
      bytes = name.bytes
      ok = bytes.length > 0
      i = 0
      while i < bytes.length
        b = erb_url_byte(bytes, i)
        if i == 0
          ok = (b >= 65 && b <= 90) || (b >= 97 && b <= 122)
        elsif b == 32 || (b >= 9 && b <= 13) || b == 47 || b == 62
          ok = false
        end
        i += 1
      end
      raise ArgumentError, "Invalid HTML5 tag name: #{name}" unless ok
      name
    end

    # Rails' `PRE_CONTENT_STRINGS`: a textarea's content follows a
    # newline, which the HTML parser drops, so a leading newline of the
    # content's own survives.
    def self.content_tag_pre(name)
      name == "textarea" ? "\n" : ""
    end

    # Emit the importmap script + per-pin modulepreload hints + a
    # module-script that imports the entry point. Mirrors Rails'
    # `javascript_importmap_tags` shape so the cross-target comparison
    # harness sees equivalent head structure.
    #
    # `pins` is the frozen array Roundhouse emits to `config/importmap.rb`
    # as `Importmap::PINS` (one `{ name:, path: }` hash per pin in the
    # source `config/importmap.rb`). When pins is nil/empty — the case
    # for the hand-written standalone specimen, before Roundhouse ingests
    # an importmap — fall back to a Turbo-only shape so the fixture stays
    # runnable on its own.
    def self.javascript_importmap_tags(pins = nil, entry = "application")
      # Lines joined by `\n` only (no indent) — matches Rails' helper
      # output where each preload link / bootstrap script is flush left
      # in the source. The first line lands at the layout's source-indent
      # column; subsequent lines start at column 0.
      #
      # The importmap-script's JSON is pretty-printed with 2-space indent
      # to match Rails' `:pretty` JSON output. Both sides are semantically
      # identical; the text comparison checks character-for-character.
      # Build the JSON via string concatenation (rather than `%(...)` with
      # `\n` escapes + `#{var}` interpolation): the TS transpiler renders
      # the latter as a template literal that bakes the Ruby source-line
      # indent into the output, breaking byte-for-byte parity with Rails'
      # pretty-printed importmap. Concat-form transpiles to a flat string
      # with `\n` escapes and matches Rails exactly.
      if pins.nil? || pins.empty?
        json = "{\n  \"imports\": {\n    \"@hotwired/turbo\": \"/assets/turbo.min.js\"\n  }\n}"
        return %(<script type="importmap" data-turbo-track="reload">) + json + %(</script>) +
          "\n" +
          %(<link rel="modulepreload" href="/assets/turbo.min.js">) +
          "\n" +
          %(<script type="module">import "@hotwired/turbo"</script>)
      end
      import_lines = pins.map { |p| "    \"#{p[:name]}\": \"#{p[:path]}\"" }.join(",\n")
      json = "{\n  \"imports\": {\n" + import_lines + "\n  }\n}"
      # importmap-rails passes `nonce: request&.content_security_policy_nonce` to each tag; the tag helper drops a nil one.
      nonce = content_security_policy_nonce
      attr = nonce.nil? ? "" : %( nonce="#{nonce}")
      parts = []
      parts << %(<script type="importmap" data-turbo-track="reload") + attr + ">" + json + %(</script>)
      pins.each do |p|
        parts << %(<link rel="modulepreload" href="#{p[:path]}") + attr + ">"
      end
      parts << %(<script type="module") + attr + %(>import "#{entry}"</script>)
      parts.join("\n")
    end
  
    # Matches Rails' `turbo_stream_from` byte-output: the stream name
    # travels through `signed-stream-name` as `signed_stream_name`
    # below spells it, and the channel that will be asked for it is
    # named beside it.
    # `channel` is the class the SUBSCRIBER will name in its identifier,
    # and it is load-bearing rather than decorative. turbo-rails 2.0.16:
    #
    #   attributes[:channel] = attributes[:channel]&.to_s || "Turbo::StreamsChannel"
    #
    # An app that writes `turbo_stream_from @room, :messages, channel:
    # "RoomMessagesChannel"` is routing the subscription AWAY from the
    # stock channel on purpose — campfire prepends a guard onto
    # Turbo::StreamsChannel that REFUSES its `:messages` streams, so the
    # custom channel is the only door onto them. Hardcoding the stock
    # channel here did not merely lose an attribute: it told the client
    # to knock on the door the app had nailed shut.
    #
    # Always passed, never defaulted in this signature — the caller is
    # the lowering, which knows the answer, and an omitted optional
    # parameter is its own hazard on the strict targets.
    def self.turbo_stream_from(stream, channel)
      %(<turbo-cable-stream-source channel="#{channel}" signed-stream-name="#{signed_stream_name(stream)}"></turbo-cable-stream-source>)
    end

    # The attribute's value: base64 of the JSON-serialized name, which
    # is the payload half of what Rails' `Turbo.signed_stream_verifier
    # .generate` writes, under a suffix that says whether it is signed.
    #
    # `--unsigned` HERE, for the targets with no `MessageVerifier` to
    # sign with (docs/pipeline/runtime.md, "A Turbo stream name is not
    # signed"). The ruby family reopens this in
    # runtime/spinel/turbo_streams.rb to write Rails' own HMAC suffix,
    # so on those lanes the value verifies under a real Rails and a
    # spelled name is refused. One writer per tree either way: this is
    # the only method that spells the suffix, and the reader
    # (`Turbo::Streams::StreamName.verified`) lives beside the reopen.
    def self.signed_stream_name(stream)
      Base64.strict_encode64(JSON.generate(stream_name_text(stream))) + "--unsigned"
    end

    # Rails' `stream_name_from`: an Array's parts joined with `:` (`turbo_stream_from 42, :updates` is "42:updates"),
    # not the Array serialized, which the subscriber decodes to another name than the broadcast's.
    def self.stream_name_text(stream)
      parts = []
      if stream.is_a?(Array)
        stream.each { |part| parts << stream_part_text(part) }
      else
        # Not `stream.to_s` or an interpolation here: the branch narrows `stream` to a String while the strict targets
        # still hold it untyped, so Go and Swift passed it on unconverted and Rust wrote its JSON quotes.
        parts << stream_part_text(stream)
      end
      parts.join(":")
    end

    def self.stream_part_text(part)
      part.to_s
    end
  
    # ── form_with primitives ─────────────────────────────────────────
    # Small typed-scalar helpers callable from macro-inlined form_with
    # expansions. Centralizes semantics that may evolve (real signed
    # tokens, CSP nonces) so they live in one runtime file rather than
    # being baked into every form_with call site at lower time.

    # Rails injects an authenticity_token hidden input as the first
    # child of every form_with-rendered form (after the optional
    # _method override). The value rides `form_authenticity_token` —
    # empty on targets without a token generator (the compare harness
    # blanks the attribute anyway), real on CRuby where the overlay
    # supplies a session-backed token (the lobsters benchmark scrapes
    # it off GET /login and POSTs it back).
    # Omitted entirely inside a broadcast render, matching Rails: a
    # turbo broadcast renders through a session-less renderer, where
    # `protect_against_forgery?` is false and `form_with` writes no
    # token input. Our broadcast renders run INSIDE the triggering
    # request (in-process after_commit), so the session — and a token —
    # would otherwise be at hand; the flag is what says "this render's
    # output is for OTHER sessions' pages". Found as a per-form byte
    # divergence in every broadcast frame by scripts/campfire-compare.
    def self.csrf_token_hidden_input
      # `== true`, not truthiness: what an UNSET module var reads as
      # is target-dependent (elixir's process-dictionary default was a
      # truthy `%{}`, which stripped this input from every page render
      # on that lane). The explicit comparison is false for every
      # target's unset shape and for `false` alike.
      return "" if @broadcast_rendering == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      %(<input type="hidden" name="authenticity_token" value="#{html_escape(form_authenticity_token)}"#{hidden_autocomplete_attr} />)
    end

    # The token input of a form that posts to `action` with `method` (its override, `delete` for a `method: :delete`
    # button): that form's own token, as Rails' `token_tag(nil, form_options:)` writes it.
    # `button_to url, params: { … }`'s hidden inputs, after the button
    # and the token. Flat and in insertion order, as `to_query` is: a
    # nested Hash or Array value is written as its string. Rails'
    # `to_form_params` grammar (`outer[inner]`, `name[]`, each value's
    # `to_param`) and its sort by name are the ruby family's
    # (runtime/spinel/hash_to_query.rb reopens this), since a poly walk
    # over untyped values and an `Array#sort` are not shapes every
    # strict target's emit answers. A nil `params:` writes nothing.
    def self.button_to_params(params)
      # Not a Hash parameter, nor an early return: an option's value reaches here untyped, and the strict targets
      # narrow it to a Hash only inside the test's own branch (as `radio_button_tag_build`'s options).
      inputs = []
      if params.is_a?(Hash)
        params.each do |key, value|
          inputs << "#{button_to_param_input(key.to_s, value)}"
        end
      end
      inputs.join
    end

    def self.button_to_param_input(name, value)
      value_attr = value.nil? ? "" : %( value="#{button_to_attr_escape(value.to_s)}")
      "<input type=\"hidden\" name=\"#{button_to_attr_escape(name)}\"#{value_attr}#{hidden_autocomplete_attr}>"
    end

    def self.csrf_token_hidden_input_for(action, method)
      return "" if @broadcast_rendering == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      %(<input type="hidden" name="authenticity_token" value="#{html_escape(form_authenticity_token_for(action, method))}"#{hidden_autocomplete_attr} />)
    end

    def self.csrf_token_hidden_input_with(token)
      return "" if @broadcast_rendering == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      return "" if token.nil? || token.is_a?(FalseClass)
      return csrf_token_hidden_input if token.is_a?(TrueClass)
      %(<input type="hidden" name="authenticity_token" value="#{attr_escape(token.to_s)}"#{hidden_autocomplete_attr} />)
    end

    # Rails' `autocomplete="off"` on a hidden input, which `load_defaults` 8.1 drops: a view of an app before it turns it
    # on (`keep_hidden_autocomplete`, the lowered render's first call).
    def self.hidden_autocomplete_attr
      @hidden_autocomplete == true ? " autocomplete=\"off\"" : ""
    end

    def self.keep_hidden_autocomplete
      @hidden_autocomplete = true
      ""
    end

    # Strict non-Ruby targets do not emit Rails::Application. The Ruby
    # family and Spinel override this with the app-specific test setting.
    def self.token_fields_omitted?
      false
    end

    # Bracket a broadcast partial render (the lowered
    # `Broadcasts.<action>(html: …)` sites generate the pair):
    #
    #   ViewHelpers.broadcast_render(ViewHelpers.begin_broadcast_render,
    #                                Views::Messages.message(self))
    #
    # TWO PLAIN CALLS, NOT A BLOCK OR A PROC — the load-bearing part is
    # left-to-right argument evaluation, which every target this file
    # transpiles to guarantees: the first argument SETS the flag, so the
    # render (the second argument) evaluates with it up, and the outer
    # call clears it and answers the html. The other spellings were
    # each written and backed out: a BLOCK dissolves on the AOT lane
    # when it captures into a heap poly proc (matz/spinel#4245), and a
    # `^() -> String` proc ARGUMENT needs a `.call` + function-type arm
    # in every one of the nine target emitters this file must lower
    # through — a wide toll for one flag toggle.
    #
    # NO `ensure`, also deliberately. A raise inside the render leaves
    # the flag set for the REMAINDER of that one request only;
    # `reset_slots!` — every lane's per-request dispatch entry — clears
    # it, so nothing leaks into later requests. (Statement-position
    # begin/ensure is likewise a construct half the targets have no
    # arm for.)
    # The namespace a `<% cache %>` key sits under, so a fragment
    # rendered FOR A BROADCAST and one rendered for a request can never
    # be served for each other.
    #
    # They are not interchangeable, and the difference is exactly the
    # thing `csrf_token_hidden_input` branches on two methods up: a
    # broadcast render omits the authenticity_token input because its
    # output is for OTHER sessions' pages. Cache them together and the
    # first render of a message decides for all of them — a request
    # warms the entry and every subscriber gets the warming session's
    # token, or a broadcast warms it and the page that posted the
    # message renders a form without one. Rails has this hazard and
    # lives with it (its cached fragment encodes render history, which
    # is the one divergence scripts/campfire-compare forgives by name);
    # separating the namespaces costs one prefix and removes it.
    #
    # A prefix rather than a flag consulted inside `Rails::Cache`,
    # because this is a VIEW-layer distinction and the store should not
    # have to know about it — and because a namespace lets broadcasts
    # keep a cache of their own instead of forgoing one.
    def self.cache_scope
      return "broadcast/" if @broadcast_rendering == true
      ""
    end

    def self.begin_broadcast_render
      @broadcast_rendering = true
      ""
    end

    def self.broadcast_render(_armed, html)
      @broadcast_rendering = false
      html
    end

    # Rails emits `<input type="hidden" name="_method" value="patch" />`
    # for forms whose semantic method is PATCH/PUT/DELETE (form's HTML
    # `method` attribute stays "post"; the server routes off _method).
    # Returns the empty string for get/post — the inline macro emits
    # this unconditionally and relies on the empty-string case being a
    # no-op concat.
    def self.method_override_input(method)
      method_str = method.to_s
      if method_str == "get" || method_str == "post"
        ""
      else
        %(<input type="hidden" name="_method" value="#{html_escape(method_str)}"#{hidden_autocomplete_attr} />)
      end
    end

    # Rails' `form_with`, BLOCKLESS ONLY.
    #
    # This is the FALLBACK that keeps the macro-inline total. The view
    # walker expands `form_with` at lower time and that is still the
    # path every template takes; what it cannot reach is a `form_with`
    # written inside an `app/helpers/` MODULE, where the options are a
    # runtime value (campfire's `FormsHelper#auto_submit_form_with`
    # forwards `attributes.merge(data: data)`) and there is no
    # accumulator to splice statements into. Unqualified, that call was
    # a bare name nothing in the tree defines: spinel dropped the
    # helper's whole body and the LINKER failed on the caller's
    # reference to it — `undefined symbol
    # _sp_FormsHelper_s_auto_submit_form_with`. Same hole, and same
    # answer, as `polymorphic_url` and `content_tag` beside it.
    #
    # NO BLOCK FORM. `form_with … do |form|` yields a FormBuilder bound
    # to a model, which is exactly the thing the macro-inline exists to
    # resolve statically; a runtime FormBuilder would need the model's
    # column types at run time. A helper that forwards a block gets the
    # blockless form's markup and the block is not called — recorded in
    # docs/pipeline/runtime.md rather than silently approximated.
    #
    # ATTRIBUTE ORDER IS RAILS': the caller's own options first, then
    # `action`, `accept-charset`, `method` — which is what
    # `html_options_for_form_with` builds and what the compare oracle
    # would read. `action` is OMITTED when no `url:` is given; Rails
    # puts the current request path there, and a form with no action
    # posts to the current URL, so the behaviour matches and the bytes
    # do not (the divergence is in docs/pipeline/runtime.md).
    #
    # The keys deleted below are the ones Rails consumes rather than
    # renders. Deleting from a `to_h.dup` — never assigning into it —
    # is the same target-portable shape `button_to` above uses: a
    # literal Symbol key written into a hash derived from an untyped
    # one is what the strict emitters reject.
    def self.form_with(opts = EMPTY_HTML_OPTS)
      attrs = opts.to_h.dup
      attrs.delete(:method)
      attrs.delete(:url)
      attrs.delete(:model)
      attrs.delete(:scope)
      attrs.delete(:format)
      attrs.delete(:builder)
      url = opts.fetch(:url, nil)
      has_url = !url.nil?
      # Not `url.to_s`: the strict targets keep the nilable read an Option, which has no to_s.
      url_text = opts.fetch(:url, "").to_s
      action = has_url ? %( action="#{html_escape(url_text)}") : ""
      # Stringify at this boundary: `opts.fetch` is Hash[Symbol, untyped]
      # and a gradual Value must not cross into `method_override_input`'s
      # `String | Symbol` param (rust `&str`). Same shape as `mail_to`.
      method_text = opts.fetch(:method, :post).to_s
      %(<form#{render_attrs(attrs)}#{action} accept-charset="UTF-8" method="post">) +
        method_override_input(method_text) +
        csrf_token_hidden_input_for(url_text, method_text) +
        "</form>"
    end

    # Rails' `text_field` (and field helpers) omits the `value`
    # attribute entirely when the record's value is nil or an empty
    # string — only emits ` value="<escaped>"` when there's content.
    # Wraps the nil-or-empty check + html_escape so the macro-inline
    # form.text_field expansion calls one typed helper instead of
    # reconstructing the conditional at each call site.
    # Map one UTF-8 byte of a `sanitize_to_id` input to its output text:
    # drop `]` (93) and UTF-8 continuation bytes (128..191) so each multi-byte
    # Unicode scalar value (including supplementary emoji) emits a single `"_"`
    # matching Rails' char-level sanitizer and `sanitize_to_id_static`; keep
    # ASCII `[-a-zA-Z0-9:.]` verbatim; replace any other byte with `"_"`.
    def self.sanitize_id_byte(b)
      return "" if b == 93 || (b >= 128 && b < 192)
      return "0123456789"[b - 48, 1].to_s if b >= 48 && b <= 57
      return "ABCDEFGHIJKLMNOPQRSTUVWXYZ"[b - 65, 1].to_s if b >= 65 && b <= 90
      return "abcdefghijklmnopqrstuvwxyz"[b - 97, 1].to_s if b >= 97 && b <= 122
      return "-" if b == 45
      return ":" if b == 58
      return "." if b == 46
      "_"
    end

    # Rails' sanitize_to_id — the default `id` a `*_tag` control derives from
    # its `name` ("tags[foo]" → "tags_foo"): single-pass O(n) UTF-8 byte walk
    # so Rust avoids quadratic char slicing and JS/TS avoids splitting UTF-16
    # surrogate pairs. The output alphabet is attr-safe by construction.
    def self.sanitize_to_id(name)
      name.bytes.map { |b| sanitize_id_byte(b) }.join("")
    end

    # A form builder's name in its fields' ids, by `Tags::Base#sanitized_object_name`: a `]` alone is a `_` there,
    # where `sanitize_to_id` drops it. `object_name_part` is a piece from the middle of one, whose last `_` stays.
    def self.object_name_part(name)
      name.gsub("][", "_").bytes.map { |b| object_name_byte(b) }.join("")
    end

    # Not a condition in the block above: Go has none that answers a value there.
    def self.object_name_byte(b)
      return "_" if b == 93
      sanitize_id_byte(b)
    end

    def self.object_name_id(name)
      id = object_name_part(name)
      id.end_with?("_") ? id[0, id.length - 1].to_s : id
    end

    # Rails' `sanitized_value`, a value's part of a radio button's or a
    # check box's id. A character past ASCII is kept: Rails drops the
    # ones that are no letter.
    def self.sanitized_id_value(text)
      # Not `chars`, which C# has no emit for.
      out = ""
      i = 0
      while i < text.length
        out = out + id_value_char(text[i, 1].to_s)
        i += 1
      end
      out.downcase
    end

    def self.id_value_char(c)
      return "_" if " .\t\n\r".include?(c)
      return "" if "!\"\#$%&'()*+,/:;<=>?@[\\]^`{|}~".include?(c)
      c
    end

    # Rails' `tag` skips a nil name and writes any other, `""` included.
    def self.name_attr(name)
      if name.nil?
        ""
      else
        %( name="#{html_escape(name.to_s)}")
      end
    end

    # Rails' `tag` skips a nil value and writes any other, `""` included.
    def self.value_attr(value)
      if value.nil?
        ""
      else
        %( value="#{html_escape(value.to_s)}")
      end
    end

    # Ruby falsiness for dynamic attribute/checked values (`nil` and boolean
    # `false` only; `"false"`, `:false`, and `:FALSE` are truthy). Using a
    # concrete union parameter keeps `render_attrs` at one read of its
    # untyped value while preserving Ruby truthiness across all strict targets.
    def self.attr_falsy?(val)
      val.nil? || val.is_a?(FalseClass)
    end

    # Shared radio_button_tag dynamic fallback across all targets (Ruby, Spinel,
    # Rust, TS, Go, Crystal, Python, Elixir, C#, Kotlin, Swift). Ruby-family
    # boots reopen `radio_button_tag` (with `*args`) and `radio_button_tag_build`
    # (for mixed String/Symbol option key normalization) in `view_helpers_ext.rb`.
    def self.untyped_attrs
      {}
    end

    def self.radio_button_tag_build(name, value, is_checked, opts)
      # Not `{}`: its first write types the values String on some strict targets, which then refuse an option's value.
      attrs = untyped_attrs
      attrs[:type] = "radio"
      attrs[:name] = name unless name.nil?
      attrs[:id] = "#{sanitize_to_id(name.to_s)}_#{sanitize_to_id(value.to_s)}"
      attrs[:value] = value unless value.nil?
      if opts.is_a?(Hash)
        opts.each do |k, v|
          # Not `attrs[k]`: a narrowed option Hash's key is untyped on strict targets.
          attrs[k.to_s.to_sym] = v
        end
      end
      attrs[:checked] = "checked" if is_checked
      "<input#{render_attrs(attrs)}>"
    end

    def self.radio_button_tag_3(name, value, third)
      if third.is_a?(Hash)
        radio_button_tag_build(name, value, false, third)
      else
        radio_button_tag_build(name, value, !attr_falsy?(third), nil)
      end
    end

    def self.radio_button_tag_4(name, value, checked, options)
      is_checked = !attr_falsy?(checked)
      if options.is_a?(Hash)
        radio_button_tag_build(name, value, is_checked, options)
      else
        radio_button_tag_build(name, value, is_checked, nil)
      end
    end

    def self.radio_button_tag(name, value, checked = false, options = nil)
      if options.nil? && checked.is_a?(Hash)
        radio_button_tag_build(name, value, false, checked)
      else
        radio_button_tag_4(name, value, checked, options)
      end
    end

    def self.optional_value_attr(value)
      if value.nil? || value.to_s.empty?
        ""
      else
        %( value="#{html_escape(value.to_s)}")
      end
    end

    # Runtime-resolved `<input ... />` for `form.text_field :x, **opts` (and
    # sibling single-field inputs whose options hash is computed at render time).
    def self.form_input_tag(ty, name, id, value_attr, opts)
      given = opts.to_h
      if given.key?(:type) && attr_falsy?(given[:type])
        given.delete(:type)
      end
      attrs = render_attrs(given)
      # Not `nil?` on the Hash's value: the strict targets type it as a JSON value, and nil's `to_s` is empty anyway.
      maxlength = given.key?(:maxlength) ? given[:maxlength].to_s : ""
      if !given.key?(:size) && !maxlength.empty?
        attrs = attrs + %( size="#{html_escape(maxlength)}")
      end
      attrs = attrs + %( type="#{html_escape(ty)}") unless given.key?(:type)
      attrs = attrs + value_attr unless given.key?(:value)
      attrs = attrs + %( name="#{html_escape(name)}") unless given.key?(:name) || name.empty?
      attrs = attrs + %( id="#{html_escape(id)}") unless given.key?(:id) || id.empty?
      "<input#{attrs} />"
    end

    # Runtime-resolved `<textarea ...>...</textarea>` for `form.text_area :x, **opts`.
    def self.form_text_area_tag(name, id, escaped_body, opts)
      given = opts.to_h
      body = escaped_body
      # Not `delete` as a branch's last statement: the strict targets read that as the branch's value, with no else.
      if given.key?(:value)
        value = given[:value].to_s
        given.delete(:value)
        body = html_escape(value)
      end
      if given.key?(:size)
        size = given[:size].to_s
        given.delete(:size)
        if !size.empty?
          parts = size.split("x")
          given[:cols] = parts[0] unless given.key?(:cols)
          given[:rows] = parts[1] if parts.length > 1 && !given.key?(:rows)
        end
      end
      attrs = render_attrs(given)
      attrs = attrs + %( name="#{html_escape(name)}") unless given.key?(:name) || name.empty?
      attrs = attrs + %( id="#{html_escape(id)}") unless given.key?(:id) || id.empty?
      "<textarea#{attrs}>\n#{body}</textarea>"
    end

    # ` value="…"` for a `form.color_field` with no `value:` (Rails
    # 8.1.4's `ColorField#render`): the record's value through
    # `validate_color_string`, so nil, or a value with no color, is
    # "#000000". Takes the column's value as `optional_value_attr` does.
    def self.color_value_attr(value)
      if value.nil?
        %( value="#000000")
      else
        %( value="#{html_escape(validated_color(value.to_s))}")
      end
    end

    # `ColorField#render`'s `options["value"] ||= …` for a computed
    # `value:`: the option as given, or the record's value through
    # `color_value_attr` when it is nil or false (`||=`). One call, so the
    # option is evaluated once. `false` is a non-String whose `to_s` is
    # "false" (`render_attrs`'s boolean-attribute check, keeping the
    # String "false"): `option == false` does not type on C# (no
    # `object == bool`) or Swift (`Any` is not `Bool`).
    def self.color_field_value_attr(option, value)
      if option.nil? || (!option.is_a?(String) && option.to_s == "false")
        color_value_attr(value)
      else
        %( value="#{html_escape(option.to_s)}")
      end
    end

    # Rails' `escape_javascript` (`JS_ESCAPE_MAP`): a backslash, `</`, a
    # line break (`\r\n`, `\n`, `\r`), a quote, a backquote and `$` are
    # escaped for a JavaScript string literal, U+2028 and U+2029 written
    # as HTML entities. nil is "".
    JS_ESCAPES = {
      "\\" => "\\\\",
      "</" => "<\\/",
      "\r\n" => "\\n",
      "\n" => "\\n",
      "\r" => "\\n",
      "\"" => "\\\"",
      "'" => "\\'",
      "`" => "\\`",
      "$" => "\\$",
    }.freeze

    # Not in the pattern: emitters spell U+2028 in a regexp as escapes Go, Crystal and Python refuse, so the two are replaced as Strings.
    JS_ESCAPE_PATTERN = /(\\|<\/|\r\n|[\n\r"']|[`]|[$])/.freeze

    def self.escape_javascript(text)
      return "" if text.nil?
      text.gsub(JS_ESCAPE_PATTERN, JS_ESCAPES).gsub("\u2028", "&#x2028;").gsub("\u2029", "&#x2029;")
    end

    # Rails' `time_select` (`Tags::TimeSelect`, actionview 8.1): the date as
    # three hidden fields, then the hour select, " : ", and the minute
    # select, each select carrying `attrs`. `value` is the record's as text
    # (a column's text or a Time's `to_s`); blank takes `now` (the request's
    # time, `YYYY-MM-DD HH:MM:SS`) with the `default:` hour and minute
    # given (-1 when not), as Rails' `default_datetime` fills what `default:` leaves out.
    # `hidden_attrs` is the html options' `disabled`, which Rails' hidden
    # date fields carry too.
    def self.time_select_html(name, id, value, now, hour, minute, attrs, hidden_attrs, separator)
      s = value
      if s.length == 8 && s[2, 1] == ":"
        s = "2000-01-01 " + s
      end
      if s.length == 5 && s[2, 1] == ":"
        s = "2000-01-01 " + s + ":00"
      end
      # Not assigned in each branch: Go scopes a variable to the branch that declares it.
      given = s.length >= 16
      src = given ? s : now
      y = src[0, 4].to_i
      mo = src[5, 2].to_i
      d = src[8, 2].to_i
      h = src[11, 2].to_i
      m = src[14, 2].to_i
      h = hour if !given && hour >= 0
      m = minute if !given && minute >= 0
      # A nested builder's name can hold an index the page gave.
      shown = html_escape(name)
      out = %(<input type="hidden" id="#{id}_1i" name="#{shown}(1i)]" value="#{y}" autocomplete="off"#{hidden_attrs} />\n)
      out = out + %(<input type="hidden" id="#{id}_2i" name="#{shown}(2i)]" value="#{mo}" autocomplete="off"#{hidden_attrs} />\n)
      out = out + %(<input type="hidden" id="#{id}_3i" name="#{shown}(3i)]" value="#{d}" autocomplete="off"#{hidden_attrs} />\n)
      out = out + time_select_options(shown, id, 4, h, 24, attrs)
      out = out + separator
      out = out + time_select_options(shown, id, 5, m, 60, attrs)
      out
    end

    # One of `time_select_html`'s selects: two-digit options 0...count, `selected` the one that matches.
    def self.time_select_options(name, id, part, selected, count, attrs)
      out = %(<select id="#{id}_#{part}i" name="#{name}(#{part}i)]"#{attrs}>\n)
      i = 0
      while i < count
        text = i < 10 ? "0#{i}" : i.to_s
        out = out + (i == selected ? %(<option value="#{text}" selected="selected">#{text}</option>\n) : %(<option value="#{text}">#{text}</option>\n))
        i += 1
      end
      out + "</select>\n"
    end

    # One attribute of a date or time field, `kind` its input's type, in Rails 8.1.4's format of a date's or a time's
    # text: `YYYY-MM-DD`, or that and `HH:MM:SS`, a fraction and a zone after it. Nothing for nil or an empty text.
    def self.temporal_attr(name, kind, value)
      return "" if value.nil?
      text = temporal_text(kind, value.to_s)
      text == "" ? "" : " #{name}=\"#{html_escape(text)}\""
    end

    def self.temporal_bound_attr(name, kind, value)
      return "" if value.nil?
      text = temporal_bound_text(kind, value)
      text == "" ? "" : temporal_attr(name, kind, text)
    end

    # Not a guess at the forms only `DateTime.parse` reads ("Jan 5", "24:00"): those raise, but for CRuby, which has it.
    def self.temporal_bound_text(kind, value)
      return "" if value == ""
      # Not the month itself: `DateTime.parse("2026-01")` raises, and Rails leaves the bound out.
      return "" if value.length == 7 && digit_shape?(value, "0000-00")
      if kind == "week" && value.length == 8 && digit_shape?(value, "0000-W00")
        week = value[6, 2].to_s.to_i
        last = iso_week_text(value[0, 4].to_s.to_i, 12, 28)
        return week > 0 && week <= last[6, 2].to_s.to_i ? value : ""
      end
      s = kind == "time" && digit_shape?(value, "00:00") ? "2000-01-01T" + value : value
      raise("a date or time field's bound #{value} is not ISO 8601") unless digit_shape?(s, "0000-00-00")
      return "" unless calendar_day?(s[0, 4].to_s.to_i, s[5, 2].to_s.to_i, s[8, 2].to_s.to_i)
      day = s[0, 10].to_s
      return day if s.length == 10
      mark = s[10, 1].to_s
      clock = s[11, 5].to_s
      seconds = digit_shape?(s[16, 3].to_s, ":00") ? s[16, 3].to_s : ""
      from = seconds == "" ? 16 : 19
      fraction = ""
      if seconds != "" && s[from, 1].to_s == "."
        fraction = leading_digits(s[20, s.length - 20].to_s)
        from = 20 + fraction.length
      end
      zone = from < s.length ? s[from, s.length - from].to_s : ""
      read = (mark == "T" || mark == " ") && digit_shape?(clock, "00:00") && zone_suffix?(zone)
      read = false if clock[0, 2].to_s.to_i > 23 || clock[3, 2].to_s.to_i > 59 || seconds[1, 2].to_s.to_i > 59
      raise("a date or time field's bound #{value} is not ISO 8601") unless read
      out = day + " " + clock + (seconds == "" ? ":00" : seconds)
      fraction == "" ? out : out + "." + fraction
    end

    def self.digit_shape?(s, shape)
      return false if s.length < shape.length
      i = 0
      while i < shape.length
        want = shape[i, 1].to_s
        got = s[i, 1].to_s
        return false if want == "0" && !"0123456789".include?(got)
        return false if want != "0" && want != got
        i += 1
      end
      true
    end

    def self.leading_digits(s)
      out = ""
      i = 0
      while i < s.length && "0123456789".include?(s[i, 1].to_s)
        out = out + s[i, 1].to_s
        i += 1
      end
      out
    end

    def self.zone_suffix?(s)
      return true if s == "" || s == "Z" || s == " UTC"
      zone = s[0, 1].to_s == " " ? s[1, s.length - 1].to_s : s
      return true if zone.length == 5 && (digit_shape?(zone, "+0000") || digit_shape?(zone, "-0000"))
      zone.length == 6 && (digit_shape?(zone, "+00:00") || digit_shape?(zone, "-00:00"))
    end

    def self.calendar_day?(year, month, day)
      return false if month < 1 || month > 12 || day < 1
      next_year = month == 12 ? year + 1 : year
      next_month = month == 12 ? 1 : month + 1
      day <= day_number(next_year, next_month, 1) - day_number(year, month, 1)
    end

    def self.temporal_text(kind, s)
      return s if s.length < 10
      return s[0, 10].to_s if kind == "date"
      return s[0, 7].to_s if kind == "month"
      return iso_week_text(s[0, 4].to_s.to_i, s[5, 2].to_s.to_i, s[8, 2].to_s.to_i) if kind == "week"
      clock = s.length >= 19 ? s[11, 8].to_s : "00:00:00"
      return s[0, 10].to_s + "T" + clock if kind == "datetime-local"
      fraction = ""
      i = s.length > 20 && s[19, 1].to_s == "." ? 20 : s.length
      while i < s.length && i < 23 && "0123456789".include?(s[i, 1].to_s)
        fraction = fraction + s[i, 1].to_s
        i += 1
      end
      clock + "." + (fraction + "000")[0, 3].to_s
    end

    # `%G-W%V`: the week of the year its Thursday is in.
    # A local for each grouped sum: most strict emitters write `(n + 2) % 7` without its parentheses.
    def self.iso_week_text(year, month, day)
      n = day_number(year, month, day)
      shifted = n + 2
      weekday = shifted % 7
      thursday = n - weekday + 3
      in_year = year
      in_year = year - 1 if thursday < day_number(year, 1, 1)
      in_year = year + 1 if thursday >= day_number(year + 1, 1, 1)
      days = thursday - day_number(in_year, 1, 1)
      week = days / 7 + 1
      zero_padded(in_year, 4) + "-W" + zero_padded(week, 2)
    end

    # Not `rjust`, which four targets have no emit for, nor a loop over the text, which Elixir has none for.
    def self.zero_padded(number, width)
      text = number.to_s
      return text if text.length >= width
      padded = "0000" + text
      padded[padded.length - width, width].to_s
    end

    # Days since 0000-03-01, a Wednesday. Not since 1970: a remainder of a negative count is not every target's same one.
    def self.day_number(year, month, day)
      y = month <= 2 ? year - 1 : year
      m = month <= 2 ? month + 9 : month - 3
      fifths = 153 * m + 2
      365 * y + y / 4 - y / 100 + y / 400 + fifths / 5 + day - 1
    end

    # ` value="…"` for a `form.datetime_local_field` on a datetime or
    # date column (Rails 8.1.4's `DatetimeLocalField`, `%Y-%m-%dT%T`),
    # from the value's text: a stored timestamp, or a Time's `to_s`,
    # starts `YYYY-MM-DD HH:MM:SS` (any fraction or zone after it is
    # dropped), and a date is `YYYY-MM-DD`, at midnight. nil, or the
    # empty text an unsaved record's column reads as, writes no value.
    # The text is the app zone's wall time when that zone is UTC, which
    # analyze requires for a datetime column.
    def self.datetime_local_value_attr(value)
      return "" if value.nil?
      s = value.to_s
      if s.empty?
        ""
      elsif s.length >= 19
        %( value="#{html_escape(s[0, 10] + "T" + s[11, 8])}")
      elsif s.length == 10
        %( value="#{html_escape(s + "T00:00:00")}")
      else
        %( value="#{html_escape(s)}")
      end
    end

    # `s` lowercased when it holds `#` and six hex digits anywhere (the
    # Regexp is unanchored), else "#000000". Probes with `s[i, n]` and
    # `include?`, not the Regexp (no portable match?).
    def self.validated_color(s)
      i = 0
      while i + 7 <= s.length
        return s.downcase if s[i, 1] == "#" && hex_digits?(s[i + 1, 6])
        i += 1
      end
      "#000000"
    end

    # Every character of `s` is a hex digit. Its own method: no nested
    # `while` (Elixir).
    def self.hex_digits?(s)
      i = 0
      while i < s.length
        return false unless "0123456789abcdefABCDEF".include?(s[i, 1])
        i += 1
      end
      true
    end

    # Rails 8.1.4's `current_page?(path)` for a path or a URL (actionview
    # url_helper.rb): false unless the request is a GET or HEAD; the path,
    # percent-decoded, against the request's path (its fullpath when the
    # path has a query), percent-decoded too, each without the `/` before
    # its query or at its end. A decoded `scheme://…` is compared with the
    # request's protocol and host (with port) in front of that path.
    # Compared as bytes, as Rails compares the unescaped strings in
    # BINARY. `ingest::current_page` writes the call with the request's
    # parts, as Strings, so no target needs a request type here:
    # `request_origin` is its protocol and host with port
    # (`http://example.org:8080`).
    def self.current_page_match?(request_method, request_path, request_fullpath, request_origin, path)
      return false unless request_method == "GET" || request_method == "HEAD"
      url = percent_decoded(path.bytes)
      here = first_byte_index(url, 63) >= 0 ? request_fullpath : request_path
      here_bytes = percent_decoded(here.bytes)
      here_bytes = joined_bytes(request_origin.bytes, here_bytes) if scheme_at_line_start?(url)
      same_bytes?(trailing_slash_trimmed(url), trailing_slash_trimmed(here_bytes))
    end

    # Rails' `%r{^\w+://}`: at the start, or after a newline, one or more
    # word bytes (ASCII letters, digits, `_`) and then `://`.
    def self.scheme_at_line_start?(bytes)
      run = 0
      i = 0
      while i < bytes.length
        b = byte_at(bytes, i)
        if b == 10
          run = 0
        elsif run > 0 && b == 58 && i + 2 < bytes.length && byte_at(bytes, i + 1) == 47 && byte_at(bytes, i + 2) == 47
          return true
        elsif run >= 0 && word_byte?(b)
          run = run + 1
        else
          run = -1
        end
        i += 1
      end
      false
    end

    def self.word_byte?(byte)
      return true if byte >= 48 && byte <= 57
      return true if byte >= 65 && byte <= 90
      return true if byte >= 97 && byte <= 122
      byte == 95
    end

    def self.joined_bytes(a, b)
      out = []
      i = 0
      while i < a.length + b.length
        if i < a.length
          out << byte_at(a, i)
        else
          out << byte_at(b, i - a.length)
        end
        i += 1
      end
      out
    end

    # Each valid `%HH` as its byte; an invalid one, and a `+`, stay as
    # written (URI's `unescape`, which `current_page?` uses).
    # One `while` stepping by 1, with `skip` passing over a sequence's
    # two hex digits: the shape Elixir's loop lowering takes.
    def self.percent_decoded(bytes)
      out = []
      skip = 0
      i = 0
      while i < bytes.length
        b = byte_at(bytes, i)
        if skip > 0
          skip = skip - 1
        elsif b == 37 && i + 2 < bytes.length && hex_value(byte_at(bytes, i + 1)) >= 0 && hex_value(byte_at(bytes, i + 2)) >= 0
          out << hex_value(byte_at(bytes, i + 1)) * 16 + hex_value(byte_at(bytes, i + 2))
          skip = 2
        else
          out << b
        end
        i += 1
      end
      out
    end

    # The byte at `i`, an Integer on every target.
    def self.byte_at(bytes, i)
      bytes[i]
    end

    # An ASCII hex digit's value, or -1.
    def self.hex_value(byte)
      return byte - 48 if byte >= 48 && byte <= 57
      return byte - 55 if byte >= 65 && byte <= 70
      return byte - 87 if byte >= 97 && byte <= 102
      -1
    end

    # The index of the first `byte` in `bytes`, or -1.
    def self.first_byte_index(bytes, byte)
      i = 0
      while i < bytes.length
        return i if byte_at(bytes, i) == byte
        i += 1
      end
      -1
    end

    # Rails' `remove_trailing_slash!`: the byte before the first `?` (with
    # none, or one at the start, the last byte) is dropped if it is `/`.
    def self.trailing_slash_trimmed(bytes)
      q = first_byte_index(bytes, 63)
      at = q > 0 ? q - 1 : bytes.length - 1
      return bytes if at < 0 || byte_at(bytes, at) != 47
      out = []
      i = 0
      while i < bytes.length
        out << byte_at(bytes, i) unless i == at
        i += 1
      end
      out
    end

    def self.same_bytes?(a, b)
      return false unless a.length == b.length
      i = 0
      while i < a.length
        return false unless byte_at(a, i) == byte_at(b, i)
        i += 1
      end
      true
    end

    # Inverse of `html_escape`'s nil-discipline: returns html_escape
    # on the value when present, empty string when nil. Used by the
    # macro-inline `form.text_area` expansion for the textarea body
    # — Rails renders an empty body when the attribute is nil rather
    # than the literal "null" / "nil". Keeping the conditional in
    # one runtime function avoids re-emitting the nil-check at every
    # call site.
    def self.escape_or_empty(value)
      if value.nil?
        ""
      else
        html_escape(value.to_s)
      end
    end

    # ── attribute rendering ──────────────────────────────────────────
    # Public so FormBuilder can call them; not the user-facing surface.
  
    # Render an HTML attribute list. Hash-valued attrs (`data: { turbo_confirm:
    # "..." }`, `aria: { labelledby: "..." }`) flatten with a kebab-prefixed
    # key — so `data: { turbo_confirm: "x" }` emits `data-turbo-confirm="x"`,
    # matching Rails ActionView's tag helper. Underscores in the inner key
    # become hyphens (turbo_confirm → turbo-confirm). Non-hash values render
    # as-is via html_escape.
    # Render an HTML attribute hash as ` name="val"` pairs. Accepts
    # Symbol-or-String keys uniformly via `k.to_s` at the iteration
    # boundary — callers pass Symbol-keyed `opts` straight through
    # without an upfront stringify pass. Nested hashes (`data: {
    # turbo_confirm: ... }`) render as `data-turbo-confirm="…"`;
    # underscores in the inner key map to hyphens to match Rails'
    # tag-helper convention.
    # A nil value means NO attribute, spelled `unless …nil?` around each
    # body rather than `next if …nil?`: the kotlin emitter stubs `next`
    # inside a `forEach` lambda as an EMPTY statement (`/* TODO Next */`,
    # `return@forEach` never emitted), so a nil value fell through and
    # rendered `checked="checked"`. The wrap is the one control shape
    # every lane compiles. (`active_record/connection.rb` still carries
    # a `next unless` — the same kotlin gap sits latent there.)
    def self.render_attrs(attrs)
      return "" if attrs.empty?
      # Concat, not `<<`: `out << s` lowers as `.add` / write-into-`&str`
      # on Kotlin/C#/Rust/Python/Elixir. Same shape as `sanitize_to_id`.
      out = ""
      attrs.each do |k, v|
        # The name bindings sit ABOVE the nil guards on purpose: the
        # TypeScript emitter declares a local where it is FIRST
        # assigned, and a first assignment inside the `unless` came out
        # as a bare (undeclared) assignment — to `name`, which in DOM
        # scope is a const global (TS2588), and to an `inner_name` the
        # sibling lines then couldn't find (TS2304).
        # Every NAME written goes through `xml_name_escape`, as Rails'
        # `tag_option` does: a key is data too, and unescaped it could
        # close the attribute and open another.
        name = xml_name_escape(k.to_s)
        # A name that escapes to "" (a blank key) is NO attribute: written
        # as ` ="…"`, the parser reads `="foo` as a name and the value's
        # later words as attributes. Rails writes a blank Symbol key that
        # way; this is stricter on purpose.
        unless v.nil? || name == ""
          # Not `v.is_a?(Hash) && name == "class"`: the typed targets narrow `v` to a Hash only under a test of its own.
          if v.is_a?(Hash)
            if name == "class"
              # Rails' `build_tag_values`: a `class:` Hash is the classes whose condition holds, not `class-<key>` attributes.
              # Not `class_v &&`: C# has no `object && bool`; `to_s == "false"` is the boolean attribute's test below.
              # Not a list built in the block: Elixir carries out of it only `out = out + …`, as the data- loop below writes.
              out = out + " class=\""
              v.each do |class_k, class_v|
                unless class_v.nil? || class_v.to_s == "false" || class_k.to_s == ""
                  out = out + (out.end_with?(" class=\"") ? "" : " ") + attr_escape(class_k.to_s)
                end
              end
              out = out + "\""
            else
              v.each do |inner_k, inner_v|
                # Rails escapes the whole `data-<inner>` name, prefix
                # included, after the dasherize.
                inner_name = xml_name_escape(k.to_s + "-" + inner_k.to_s.tr("_", "-"))
                unless inner_v.nil? || inner_name == ""
                  out = out + " #{inner_name}=\"#{attr_escape(nested_attr_text(inner_name, inner_v))}\""
                end
              end
            end
          elsif boolean_attr?(name)
            # A boolean attribute's mere presence is its value — Rails
            # renders `hidden: true` as `hidden="hidden"` and OMITS a
            # falsy one (`false`/`nil`) entirely, because `disabled="false"`
            # still reads as disabled to a browser. Any truthy value —
            # including the String `"false"` — renders `name="name"`.
            out = out + " #{name}=\"#{name}\"" unless attr_falsy?(v)
          else
            out = out + " #{name}=\"#{attr_escape(attr_value_text(name, v))}\""
          end
        end
      end
      out
    end

    # Rails' `ERB::Util.xml_name_escape` (activesupport 8.1.4,
    # core_ext/erb/util.rb), which `tag_option` applies to every
    # attribute name: a blank name is "", a valid XML name is itself,
    # and otherwise a first character outside the name-START set and
    # each later character outside the name set become "_".
    #
    # The ASCII part of those sets is exact: start is `@ : A-Z _ a-z`,
    # and a later character may also be `- . 0-9`. NON-ASCII is
    # conservative: Rails keeps most characters from U+00C0 up (`é`
    # stays `é`), and here a non-ASCII character becomes "_" — one per
    # character on CRuby, and on a target whose regexps match bytes or
    # UTF-16 units, one per unit. Either way the name is plain ASCII.
    # Keeping one would need Rails' Unicode ranges in a character class,
    # which not every target's regexp engine reads the same. Likewise
    # "blank" is ASCII whitespace only: a name of Unicode spaces renders
    # "_"s where Rails gives "".
    #
    # The SHAPE is Rails' own (a gsub over the name, then the first
    # character), spelled with what every target emits and runs on every
    # page: a constant pattern, `gsub` with a String replacement, and
    # `[i, n]` slices of an ASCII String. Not a byte walk: elixir has no
    # `while`, and swift marks a call that can raise (`erb_url_byte`)
    # `throws`, which an attribute loop's closure cannot call. No `\A`
    # anchor either (JavaScript has none): the first character is
    # sliced out and checked on its own. A valid name — every name a
    # template writes by hand — is one scan and comes back as itself.
    XML_NAME_INVALID_CHAR = /[^@:A-Z_a-z.0-9-]/.freeze
    XML_NAME_INVALID_START = /[^@:A-Z_a-z]/.freeze
    XML_NAME_BLANK_CHAR = /[\t\n\x0b\f\r ]/.freeze

    def self.xml_name_escape(name)
      escaped = name.gsub(XML_NAME_INVALID_CHAR, "_")
      return "" if escaped != name && name.gsub(XML_NAME_BLANK_CHAR, "") == ""
      return escaped if escaped == ""
      head = escaped[0, 1].to_s
      fixed = head.gsub(XML_NAME_INVALID_START, "_")
      return name if fixed == head && escaped == name
      fixed + escaped[1, escaped.length - 1].to_s
    end

    # The TEXT of one attribute value, before escaping: `to_s` here,
    # which is every scalar. Rails does more for an Array value — it
    # joins with spaces, and a `class:` Array is its conditional form
    # (`[ "direct", unread: membership.unread? ]`: Strings as they are,
    # a Hash's keys by truthiness) — and campfire's `link_to_room`
    # forwards exactly that through `**attributes` to `render_attrs`,
    # where no compile-time loop can collapse it. That walk over an
    # untyped Array is not a shape every strict emitter answers (an
    # `is_a?(Array)` arm here red the Rust, C# and Elixir lanes on one
    # push), so it lives in runtime/spinel/attr_value_text.rb, a
    # reopen of THIS method required by both ruby-family boots — the
    # same split `to_query_value` makes for `Hash#to_query`.
    def self.attr_value_text(name, v)
      v.to_s
    end

    # The same for a value under `data:` or `aria:`, named in full
    # (`data-items`). Rails writes a list or a Hash there as JSON, or as
    # an `aria:` one's tokens: the ruby families' reopen, beside the one
    # above and for its reason.
    def self.nested_attr_text(name, v)
      v.to_s
    end

    # The HAML compiler's shortcut-class merge (`src/haml.rs`'s
    # `element`): `.g{ class: k }` folds the `.g` shortcut and the hash
    # `class:` value together, matching Haml 7.5.1's own runtime
    # semantics rather than dropping one side. `static_classes` is the
    # folded `.class` shortcuts, already space-joined, in source order;
    # `value` is the hash `class:`'s own (scalar) value — an Array
    # LITERAL `class:` value is chained one element at a time by the
    # compiler instead (each element is its own `haml_class` call), so
    # this method only ever sees a scalar.
    #
    # Semantics (MEASURED against Haml 7.5.1): nil, false and ""
    # leave `static_classes` alone — Haml never renders a bare
    # `class=""` when a shortcut class is present. Otherwise the value
    # is stringified and split on whitespace, and each token is
    # appended unless already present (first occurrence wins — a
    # shortcut class a dynamic value repeats does not duplicate).
    # Escaping stays in `render_attrs`/`attr_value_text`, which already
    # escapes the merged String exactly once.
    def self.haml_class(static_classes, value)
      text = value.to_s
      return static_classes if value.nil? || text == "false" || text == ""
      tokens = static_classes.split(" ")
      text.split(" ").each do |tok|
        tokens << tok unless tokens.include?(tok)
      end
      tokens.join(" ")
    end

    # Not without the "_" for an empty value: Haml 7.5.1 leaves out nil and false alone.
    def self.haml_id(static_id, value)
      return static_id if value.nil? || value.is_a?(FalseClass)
      static_id + "_" + value.to_s
    end

    # Rails ActionView's `BOOLEAN_ATTRIBUTES`, verbatim — the attributes
    # whose presence alone is the value. The compile-time attribute
    # loops carry the same list in `attr_parts::is_boolean_attr`, and
    # the two must not drift.
    #
    # The SHAPE is the story: one `||` chain of `String == literal`,
    # because a runtime construct must be spellable by the weakest of
    # the nine target emitters and every richer spelling lost a lane. A
    # `case` has no TypeScript arm; an Array constant mis-types on rust
    # (`&str == str`, E0277) and go (`[]interface{}` vs
    # `slices.Contains`) and throws on kotlin; a String CONSTANT
    # receiver lowers as a TYPE on rust (`BOOLEAN_ATTRIBUTES::contains`)
    # and as `object` on C# (CS1929); a `" a" \` continuation is a
    # StringInterp the rust const emitter declines; and `include?` with
    # a String-typed ARGUMENT loses rust again (bridged `contains`
    # passes the arg unborrowed — `String: Pattern` E0277). String
    # equality against a literal is the one comparison every lane
    # already spells.
    def self.boolean_attr?(name)
      name == "allowfullscreen" || name == "allowpaymentrequest" ||
        name == "async" || name == "autofocus" || name == "autoplay" ||
        name == "checked" || name == "compact" || name == "controls" ||
        name == "declare" || name == "default" || name == "defaultchecked" ||
        name == "defaultmuted" || name == "defaultselected" || name == "defer" ||
        name == "disabled" || name == "enabled" || name == "formnovalidate" ||
        name == "hidden" || name == "indeterminate" || name == "inert" ||
        name == "ismap" || name == "itemscope" || name == "loop" ||
        name == "multiple" || name == "muted" || name == "nohref" ||
        name == "nomodule" || name == "noresize" || name == "noshade" ||
        name == "novalidate" || name == "nowrap" || name == "open" ||
        name == "pauseonexit" || name == "playsinline" || name == "pubdate" ||
        name == "readonly" || name == "required" || name == "reversed" ||
        name == "scoped" || name == "seamless" || name == "selected" ||
        name == "sortable" || name == "truespeed" || name == "typemustmatch" ||
        name == "visible"
    end
  end
end

# turbo-rails' helper modules, which a component includes for `turbo_frame_tag` / `turbo_stream_from` (maybe's
# ApplicationComponent). Not their methods here: a template's calls are lowered where they are written, and a call
# from Ruby code stays an unknown method.
module Turbo
  module FramesHelper
  end

  module StreamsHelper
  end
end
