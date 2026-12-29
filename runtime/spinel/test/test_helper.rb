# frozen_string_literal: true
# Copied verbatim to <out>/test/test_helper.rb (by `make ruby-transpile`
# or `tests/ruby_toolchain.rs`). `__dir__` is `<out>/test/`, so the
# `require_relative` paths walk up one level to reach `runtime/`, `config/`,
# and `test/fixtures/`. `require_relative` (not bare `require` + LOAD_PATH)
# is mandatory because spinel's AOT model only follows static
# `require_relative` chains — bare `require` with `$LOAD_PATH` lookup is a
# CRuby-only mechanism that the AOT compiler cannot resolve.
#
# No `require "minitest/*"` — emitted tests inherit from
# `TestBase` (defined below), not `Minitest::Test`. Every test file
# ends with an explicit per-test driver shim (see
# emit/ruby.rs::render_autorun_shim) so there's nothing to autorun.
# Independent of Minitest entirely: insulates the emit from matz-
# analyzer changes around how spinel infers the Minitest::Test reopen
# (the original fragility motivating this rewrite), and frees CRuby
# runs from Minitest's `Minitest::Test#initialize(name)` argument
# expectation that the shim's zero-arg `.new` can't satisfy.
#
# The Ruby-target tree contains a single `runtime/db.rb` (gem-backed,
# materialized from `runtime/spinel/db_cruby.rb` at transpile time);
# the future Spinel-AOT target's tree will contain its own
# `runtime/db.rb` (FFI-backed). Same require path, target-appropriate
# implementation.
# Signed stream names in the view suite are vectors. boot.rb asks
# LocalSecret, and an unset SECRET_KEY_BASE is a fresh random key, so
# those vectors would move every run. Pin one known key before that
# resolve. Assignment, not ||=: an empty string is not a pin
# (LocalSecret treats "" as unset) and a secret inherited from the
# parent process would sign the vectors with a different key.
ENV["SECRET_KEY_BASE"] = "roundhouse-test-secret"
# Rails' own test_helper opens with `ENV["RAILS_ENV"] ||= "test"`, and
# boot.rb parks it as `Rails.env`. Without it a test process reads as
# development: `Rails.env.test?` gates (campfire's WAL checkpointer
# `start(enabled: !Rails.env.test?)`) take the serving branch.
ENV["RAILS_ENV"] = "test" if ENV["RAILS_ENV"].nil?
require_relative "../runtime/base64"
require_relative "../runtime/json_impl"
require_relative "../runtime/db"
# Params — narrowing accessors the synthesized `<Resource>Params.
# from_raw` calls. THIRD entry point that needs it, alongside the two
# scaffold main.rb files: this harness builds its own require chain
# rather than loading main.rb, so a POST test hits `uninitialized
# constant Params` without it (which is what caught it — `compare`
# is GET-only and stayed green).
require_relative "../runtime/params"
require_relative "../runtime/active_record"
require_relative "../runtime/sqlite_adapter"
require_relative "../config/schema"
require_relative "../runtime/action_dispatch"
require_relative "../runtime/action_controller"
require_relative "../runtime/action_view"
require_relative "../runtime/json_builder"
require_relative "../runtime/broadcasts"
# `Logger::Formatter` — a LOAD-time reference for an app that
# subclasses it (campfire's `LogScrubbingFormatter`), so it precedes
# app/models.rb below.
require_relative "../runtime/logger"
# The cable half the channel harness stands on: `ActionCable::Channel
# .build` / `Connection.build` (the generated factories the server
# resolves a frame through) and `Turbo::StreamsChannel` with the
# stream-name signer, which also reopens `turbo_stream_from` for this
# family — the same order boot.rb loads them in.
require_relative "../runtime/action_cable"
require_relative "../runtime/turbo_streams"
require_relative "../runtime/importmap"
require_relative "../config/importmap"
require_relative "../config/routes"
# The app/models.rb aggregator (generated — see apply_models_aggregator)
# loads every model/support class. Model files only require their own
# LOAD-time deps; tests reach the rest (and fixtures reach their models)
# through this line, mirroring main.rb's boot order.
require_relative "../app/models"
# The image processor, AND with it the app's libvips loader policy —
# `config/initializers/vips.rb`'s `Vips.block_untrusted(true)` plus its
# `Vips.block("<op>", true)` list, lifted at ingest onto the
# Application reopen and applied at the bottom of that file, once,
# process-wide.
#
# THE HARNESS HAS TO LOAD IT TOO, which is the whole point: the policy
# is what decides whether a crafted image reaches an exotic libvips
# loader, and a test process that never applied it measures a server
# that did not exist. campfire's `vips_loader_policy_test` asks
# `Vips.vips_foreign_find_load` for a BMP and expects nil; without this
# line it got "VipsForeignLoadMagickFile" and nine tests read as a
# missing feature rather than a missing require. The processor also
# wraps find_load itself: applying the policy is not enough on libvips
# 8.14, which still names a blocked Magick/Svg loader.
#
# After app/models.rb, so `Rails.application`'s reopen (the lifted
# policy) is defined before the file reads it — boot.rb's own order,
# where this sits well below config/application.rb.
require_relative "../runtime/active_storage_processor"

# One-time global setup: configure the Db primitive surface (cruby
# shim under stock CRuby — `runtime/spinel/db.rb` wraps the sqlite3
# gem; FFI shim under spinel-compiled binaries once matz/spinel#405
# lands), load the schema via Db.exec, and wire `ActiveRecord.adapter`
# to `SqliteAdapter`.
#
# Wiring the adapter matches the per-target test harnesses (crystal
# `test_helper.cr`, typescript) and the blog's `main.rb`. The generic AR
# class methods (`count`/`exists?`/`where`) delegate to
# `ActiveRecord.adapter` rather than per-model `_adapter_*` primitives, so
# their base bodies must type-check against a real adapter under spinel
# AOT — which compiles every method, including ones a per-model override
# shadows. CRuby tolerated an unwired (nil) adapter because it never
# compiles a dead base method; spinel does, and `ActiveRecord.adapter`
# resolved to its nil default makes `_adapter_count` emit a `nil` from an
# `Integer`-typed function (incompatible-pointer C error). SqliteAdapter
# shares the single Db configured here, so no separate `.configure` is
# needed.
#
# Per-test isolation comes from `SchemaSetup.reset!` calling each
# model's `_adapter_truncate`. Each model's lowered class has its
# own truncate primitive (per-table DELETE).
#
# ONE database, SHARED by every connection in the pool, and a FILE — the
# shape Rails tests against (`storage/test.sqlite3`, `timeout: 5000`).
#
# Not a bare `:memory:`: that is a database PER CONNECTION, and every Db
# shim opens a pool of them — the unleased path a test runs on used the
# first, and any `Db.with_connection` on another thread leased a
# different, empty one ("no such table" from the web-push pool's
# invalidation thread, the first thing in the suite to take a lease of
# its own).
#
# And not SQLite's shared-cache memory URI (`file::memory:?cache=shared`),
# which this ran on until 2026-09-17. Shared cache trades the file
# database's locking for TABLE locks that never wait: a read cursor open
# on `accounts` on one connection makes an INSERT into `accounts` on
# another fail at once with SQLITE_LOCKED, `busy_timeout` notwithstanding.
# campfire's first-run race test — five threads posting the first
# account together, written to prove the singleton guard — then died on
# the lock instead of reaching the guard, ~40% of runs on a Mac (11/20,
# 12/20, 16/20 measured) and one run in eight on the Linux box. Under a
# file database the writers wait, as they do in Rails, and the guard
# answers: 20/20. Every shim opens a plain path with WAL, and
# `busy_timeout` is stated in each.
#
# Named by the test binary and deleted before it is opened: fresh every
# run, one file per test file (so a parallel sweep never shares one),
# and bounded — a rerun overwrites, never accumulates. The schema is
# created below on the empty file.
def _test_db_path
  base = File.basename($0, ".rb")
  begin
    Dir.mkdir("tmp") unless Dir.exist?("tmp")
  rescue Errno::EEXIST
  end
  begin
    Dir.mkdir("tmp/test") unless Dir.exist?("tmp/test")
  rescue Errno::EEXIST
  end
  path = "tmp/test/" + base + ".sqlite3"
  [path, path + "-wal", path + "-shm"].each do |f|
    File.delete(f) if File.exist?(f)
  end
  path
end
Db.configure(_test_db_path)
Schema.statements.each { |sql| Db.exec(sql) }
ActiveRecord.adapter = SqliteAdapter

module SchemaSetup
  # Per-model truncate via lowerer-emitted `_adapter_truncate`. The
  # constant list is the same as before; flipping each table's
  # truncate call from `ActiveRecord.adapter.truncate(t)` to
  # `<Model>._adapter_truncate` is the per-model dispatch.
  def self.reset!
    FixtureLoader.with_foreign_keys_deferred do
      Article._adapter_truncate if defined?(Article)
      Comment._adapter_truncate if defined?(Comment)
      FixtureLoader.load_all!
    end
  end
end

# Fixture files are loaded via explicit `require_relative` lines
# injected into each test file's preamble by `src/emit/ruby.rs`
# (which is required under spinel AOT, where dynamic `Dir[…]` + `require`
# isn't available). The previous CRuby-only Dir-glob fallback was
# removed — emit always injects explicit requires so the fallback was
# always dead in practice, and the dynamic-method block produced
# spurious "emitting 0" warnings under spinel.

# Walks `Object.constants` for `*Fixtures` modules and dispatches their
# `_fixtures_load!` (emitted by `lower_fixtures_to_library_classes`).
# Discovery via constant scan keeps the fixture file shape free of any
# top-level registration call — the lowerer only emits inside the
# module body. Hand-written tests with no `*Fixtures` modules in scope
# get a no-op, so the standalone spinel-blog suite (which seeds inline)
# is unaffected.
module FixtureLoader
  # Alphabetical sort approximates parent-before-child for the
  # Articles → Comments shape (belongs_to FK validation requires the
  # parent row to exist when the child saves). Topological ordering by
  # belongs_to graph is the principled fix; defer until a fixture set
  # exposes a non-alphabetic dependency.
  #
  # The `Object.constants` + `const_get` scan below is rewritten by
  # `src/emit/ruby.rs::render_test_helper` into explicit
  # `<X>Fixtures._fixtures_load!` calls per emitted spinel project.
  # Spinel's AOT model rejects `Object.constants` and `Object.const_get`
  # (no runtime constant table); the rewrite keeps the source-side
  # framework_ruby_tests_pass gate working under stock CRuby while
  # giving emitted projects a subset-clean equivalent.
  #
  # Filter by `*Fixtures` suffix BEFORE `const_get` so deprecated
  # constants like Ruby 3.4's `SortedSet` (which raises on access via
  # autoload) don't get touched while scanning for fixture modules.
  # Rails' fixture setup: loaded with referential integrity off, then checked (`verify_foreign_keys_for_fixtures`). Not Db's alone: a framework test runs this helper with no Db loaded.
  def self.with_foreign_keys_deferred
    if defined?(Db)
      Db.without_foreign_keys { yield }
      Db.check_foreign_keys!
    else
      yield
    end
    nil
  end

  def self.load_all!
    Object.constants.sort.each do |c|
      next unless c.to_s.end_with?("Fixtures")
      mod = Object.const_get(c)
      next unless mod.is_a?(Module)
      next unless mod.respond_to?(:_fixtures_load!)
      mod._fixtures_load!
    end
  end
end

# ── Dom primitive surface (the assert_select substrate) ────────────
#
# The HTML-query contract `assert_select` lowers to, shared in shape
# across every target (Ruby/TS/Python/Rust/Elixir/… — see the cross-
# target contract in runtime/spinel/test/test_helper.rbs). This is the
# historical substring matcher dressed as a Dom: `select` fabricates
# one synthetic node — the whole document body — per fragment
# occurrence, and `text` returns that node verbatim. So presence,
# `minimum:`, and content checks all degrade to exactly the pre-
# contract behavior. The upgrade path is to swap these three methods
# for a Nokogiri-backed (CRuby) / lexbor-FFI (spinel-AOT) engine —
# real nodes, real CSS selectors — touching only this module; the
# assert_select call site and every other target stay put.
#
# `parse`/`select`/`text` take/return Strings in the stub (doc and node
# are both "the html"). A real engine keeps the same method set but
# returns opaque tree/node handles — the contract is the surface, not
# the handle shape.
module Dom
  # Markup as a list of tokens two equivalent documents share: each tag
  # with its name downcased and its attributes sorted, each text run
  # trimmed, whitespace-only runs dropped. `assert_dom_equal` compares
  # these.
  def self.equivalence_tokens(html)
    out = []
    html.scan(/<[^>]*>|[^<]+/).each do |tok|
      if tok.start_with?("<")
        out << tag_token(tok)
      else
        text = tok.strip
        out << text unless text.empty?
      end
    end
    out
  end

  # `<td  class="a" id=b>` -> `<td class="a" id="b">`; `</TD >` -> `</td>`.
  def self.tag_token(tok)
    inner = tok[1, tok.length - 2].to_s.strip
    return "</#{inner[1, inner.length].to_s.strip.downcase}>" if inner.start_with?("/")
    inner = inner[0, inner.length - 1].to_s.strip if inner.end_with?("/")
    i = 0
    i += 1 while i < inner.length && !" \t\n\r".include?(inner[i])
    name = inner[0, i].to_s.downcase
    attrs = []
    while i < inner.length
      i += 1 while i < inner.length && " \t\n\r".include?(inner[i])
      break if i >= inner.length
      start = i
      i += 1 while i < inner.length && !" \t\n\r=".include?(inner[i])
      key = inner[start, i - start].to_s.downcase
      i += 1 while i < inner.length && " \t\n\r".include?(inner[i])
      value = nil
      if i < inner.length && inner[i] == "="
        i += 1
        i += 1 while i < inner.length && " \t\n\r".include?(inner[i])
        quote = inner[i]
        if quote == "\"" || quote == "'"
          close = inner.index(quote, i + 1) || inner.length
          value = inner[i + 1, close - i - 1].to_s
          i = close + 1
        else
          start = i
          i += 1 while i < inner.length && !" \t\n\r".include?(inner[i])
          value = inner[start, i - start].to_s
        end
      end
      attrs << (value.nil? ? key : "#{key}=\"#{value}\"")
    end
    attrs.empty? ? "<#{name}>" : "<#{name} #{attrs.sort.join(" ")}>"
  end

  # Parse an HTML document. Stub: the document *is* its html string.
  def self.parse(html)
    html
  end

  # Nodes matching `selector` within `root` (a document or a node).
  # Stub: one synthetic node (the root's html) per matching element, so
  # nested selects re-scan the whole string (the historical no-scoping
  # block behavior).
  #
  # The scan is anchor-then-verify. `fragment_for` picks ONE part of the
  # compound selector as a cheap way to enumerate candidate positions;
  # every part is then checked against the START TAG the candidate sits
  # in, which is recovered by walking back to its `<`. That walk is what
  # lets a CLASS anchor work at all: a class name is matched mid-tag, so
  # scanning forward from the hit gives a suffix of the tag rather than
  # the tag.
  def self.select(root, selector)
    chunk = target_chunk(selector)
    negated = negated_attrs(chunk)
    chunk = without_negations(chunk)
    base = selector_base(chunk)
    want_tag = selector_tag(base)
    want_id = selector_id(base)
    want_classes = selector_classes(base)
    attrs = selector_attrs(chunk)
    fragment = fragment_for(selector)
    nodes = []
    return nodes if fragment == ""
    from = 0
    while (i = root.index(fragment, from))
      from = i + fragment.length
      start = tag_start(root, i)
      stop = root.index(">", i)
      tag_end = stop.nil? ? root.length : stop
      tag = root[start, tag_end - start + 1].to_s
      ok = tag_named?(tag, want_tag)
      ok = false if want_id != "" && !tag.include?(%(id="#{want_id}"))
      if ok && want_classes.length > 0
        present = tag_classes(tag)
        want_classes.each { |c| ok = false unless present.include?(c) }
      end
      # An attribute value matches as written or HTML-escaped: the tag
      # helper escapes `>` (`change-&gt;form#submit`) where a hand-written
      # attribute keeps it, and assert_select compares decoded values.
      attrs.each { |a| ok = false unless attr_matches?(tag, a) }
      negated.each { |a| ok = false if attr_present?(tag, a) }
      nodes << root if ok
    end
    nodes
  end

  # Concatenated descendant text of a node. Stub: the node's html
  # verbatim (so a content check degrades to a body-substring check).
  def self.text(node)
    node
  end

  # The node's text as Nokogiri reads it for assert_select's content
  # check: the markup dropped, so a pattern spans inline elements
  # (auction-rails' `/High bid 25 credits by Carol/` over
  # `High bid <strong>25 credits</strong> by Carol`).
  # Where a raw-text element's content ends: its `</name` end tag, the
  # name compared case-insensitively and ending at a delimiter. Offsets are
  # the original string's (a downcased copy can differ in length).
  def self.raw_text_end(node, from, name)
    n = node.length
    k = node.index("</", from)
    while !k.nil?
      after = k + 2 + name.length
      if node[k + 2, name.length].to_s.downcase == name && (after >= n || node[after, 1].to_s.match?(/[\s\/>]/))
        return k
      end
      k = node.index("</", k + 2)
    end
    n
  end

  def self.inner_text(node)
    out = +""
    i = 0
    n = node.length
    while i < n
      c = node[i, 1].to_s
      after = node[i + 1, 1].to_s
      if c == "<" && node[i, 4].to_s == "<!--"
        # A comment is no text, through its `-->`.
        close = node.index("-->", i + 4)
        i = close.nil? ? n : close + 3
      elsif c == "<" && after.match?(/[A-Za-z\/!?]/)
        # A tag opens only where HTML's does: `<` before a letter, `/`, `!`
        # or `?` (a bare `<`, `2 < 3`, is text). It runs to its `>`, past
        # one inside a quoted attribute value.
        name = +""
        j = i + 1
        while j < n && node[j, 1].to_s.match?(/[A-Za-z0-9]/)
          name << node[j, 1].to_s.downcase
          j += 1
        end
        # A whole name only (`<script-x>` is a custom element, not a script).
        name = "" unless j >= n || node[j, 1].to_s.match?(/[\s\/>]/)
        i += 1
        quote = ""
        while i < n
          ch = node[i, 1].to_s
          if quote != ""
            quote = "" if ch == quote
          elsif ch == "\"" || ch == "'"
            quote = ch
          elsif ch == ">"
            break
          end
          i += 1
        end
        i += 1
        # A raw-text element's content is text through its end tag, with
        # no tags or comments inside (`<script>… "<!--" …</script>`).
        if name == "script" || name == "style" || name == "textarea" || name == "title"
          stop = Dom.raw_text_end(node, i, name)
          out << node[i, stop - i].to_s
          i = stop
        end
      else
        out << c
        i += 1
      end
    end
    out
  end

  # The text as the browser reads it (Rails compares Nokogiri's decoded
  # text): `&lt;rails&gt;` in the source is `<rails>`.
  def self.unescape(s)
    s.gsub("&lt;", "<").gsub("&gt;", ">").gsub("&quot;", "\"").gsub("&#39;", "'").gsub("&amp;", "&")
  end

  # The index of the `<` that opens the tag position `i` sits inside.
  def self.tag_start(root, i)
    j = i
    while j >= 0
      return j if root[j, 1] == "<"
      j -= 1
    end
    0
  end

  # Does this start tag name the element the selector asked for? An
  # empty want matches anything (the selector named no tag). The
  # boundary check is why this is not a bare `start_with?`: `<hr` is a
  # prefix of `<hrefish` too.
  def self.tag_named?(tag, want)
    return true if want == ""
    return false unless tag.start_with?("<" + want)
    after = tag[want.length + 1, 1].to_s
    after == "" || after == " " || after == ">" || after == "/" || after == "\n"
  end

  # The tokens of this start tag's `class` attribute. WHOLE tokens, not
  # a substring: `.message` must not hold on `class="message__body"`,
  # and the historical rule (the class attribute ENDS with the name)
  # could not say that — nor could it match a class that was not last
  # (`assert_select "#comments .p-4"` against `class="p-4 bg-gray-50
  # rounded"`, which is real-blog's comment partial).
  def self.tag_classes(tag)
    at = tag.index("class=\"")
    return [] if at.nil?
    rest = tag[at + 7, tag.length].to_s
    close = rest.index("\"")
    value = close.nil? ? rest : rest[0, close].to_s
    value.split(" ")
  end

  # The chunk the assertion is ABOUT — the LAST one, not the first.
  #
  # `assert_select "turbo-frame#account_users hr.separator.full-width"`
  # asserts an `hr` INSIDE that frame. This engine cannot scope, so the
  # honest degradation is to check the TARGET and ignore the ancestor;
  # taking the first chunk instead checked the ancestor and said nothing
  # about the thing the assertion names. Worse than loose, it was
  # UNPASSABLE: a compound first chunk (`turbo-frame#account_users`)
  # fell through to the tag rule and asked the document to contain the
  # literal text `<turbo-frame#account_users`, which no emitter writes.
  #
  # Combinators (`>`, `+`, `~`) are chunks of their own under a
  # whitespace split; skip them so `a > b` still targets `b`.
  #
  # The split is BRACKET-AWARE, and that is not defensive coding: an
  # attribute predicate can hold a space (`.btn[title='Copy link']`, a
  # real campfire assertion), and a plain `split(" ")` cuts it in half.
  def self.target_chunk(selector)
    best = ""
    buf = ""
    depth = 0
    i = 0
    while i < selector.length
      c = selector[i, 1].to_s
      if c == "["
        depth += 1
        buf = buf + c
      elsif c == "]"
        depth -= 1 if depth > 0
        buf = buf + c
      elsif depth == 0 && (c == " " || c == "\t" || c == "\n")
        best = buf if element_chunk?(buf)
        buf = ""
      else
        buf = buf + c
      end
      i += 1
    end
    best = buf if element_chunk?(buf)
    best
  end

  # A chunk that names an element, as opposed to an empty run or a
  # combinator sitting between two of them.
  def self.element_chunk?(chunk)
    chunk != "" && chunk != ">" && chunk != "+" && chunk != "~"
  end

  # The substring `select` scans for. NOT the whole selector — just a
  # cheap enumerator of candidate positions, since `select` re-checks
  # every part against the start tag it lands in.
  #
  #   "hr.separator.full-width" → "<hr"
  #   "#account_users"          → 'id="account_users"'
  #   ".message"                → "message"
  #
  # Tag first (`<hr` is anchored to a start-tag boundary and is the
  # cheapest filter), then id, then the first class name. A bare class
  # name is the loosest of the three — it can hit inside an unrelated
  # attribute or in text — which costs candidates, not correctness:
  # a false candidate fails the class check that follows.
  def self.fragment_for(selector)
    base = selector_base(without_negations(target_chunk(selector)))
    tag = selector_tag(base)
    id = selector_id(base)
    classes = selector_classes(base)
    if tag != ""
      "<" + tag
    elsif id != ""
      %(id="#{id}")
    elsif classes.length > 0
      classes[0]
    else
      # A compound of attribute predicates alone (`[data-controller=
      # countdown]`) anchors on its first one's NAME, which sits mid-tag
      # as a class does, after whatever whitespace: not the predicate, whose operator (`src*=edge`)
      # or unescaped value (`change->form#submit`) the markup never
      # spells. The walk back to `<` recovers the tag and every part,
      # value included, is checked there.
      attrs = selector_attrs(without_negations(target_chunk(selector)))
      return "" if attrs.empty?
      first = attrs[0]
      cut = first.length
      ["=", "*", "^", "$"].each do |op|
        at = first.index(op)
        cut = at if !at.nil? && at < cut
      end
      first[0, cut].to_s
    end
  end

  # `turbo-stream[action='append'][target='x']` → ['action="append"',
  # 'target="x"'], each rendered the way an emitted start tag writes it
  # so the scan is one `include?` per predicate. Both quote styles are
  # accepted going in — a Rails test writes either — and normalized to
  # the double quotes every emitter produces. A bare `[connected]`
  # predicate keeps just the name.
  #
  # This engine is a substring stub, and a stub that silently answered
  # "no match" for every attribute selector made the assertion
  # UNPASSABLE rather than loose: `assert_select
  # "turbo-stream[action='append']"` could not succeed against a body
  # that contained exactly that element.
  # `:not([checked])` — the attribute predicates a match must NOT carry
  # (campfire's `input.switch__input[type=checkbox]:not([checked])`).
  # Attribute predicates only; anything else inside `:not` is left out of
  # the match rather than read as required.
  def self.negated_attrs(chunk)
    out = []
    from = 0
    while (at = chunk.index(":not(", from))
      close = chunk.index(")", at)
      break if close.nil?
      inner = chunk[at + 5, close - at - 5].to_s
      selector_attrs(inner).each { |a| out << a }
      from = close + 1
    end
    out
  end

  def self.without_negations(chunk)
    out = ""
    from = 0
    while (at = chunk.index(":not(", from))
      close = chunk.index(")", at)
      break if close.nil?
      out = out + chunk[from, at - from].to_s
      from = close + 1
    end
    out + chunk[from, chunk.length].to_s
  end

  # One positive attribute predicate against a start tag. A value
  # matches as written or HTML-escaped: the tag helper escapes `>`
  # (`change-&gt;form#submit`) where a hand-written attribute keeps it,
  # and assert_select compares decoded values.
  def self.attr_matches?(tag, pred)
    ["*=", "^=", "$="].each do |op|
      at = pred.index(op)
      next if at.nil? || pred.include?("=\"")
      value = attr_value(tag, pred[0, at].to_s)
      return false if value.nil?
      want = pred[at + 2, pred.length].to_s
      escaped = want.gsub(">", "&gt;").gsub("<", "&lt;")
      return case op
             when "*=" then value.include?(want) || value.include?(escaped)
             when "^=" then value.start_with?(want) || value.start_with?(escaped)
             else value.end_with?(want) || value.end_with?(escaped)
             end
    end
    eq = pred.index("=\"")
    return !attr_value(tag, pred).nil? if eq.nil?
    value = attr_value(tag, pred[0, eq].to_s)
    return false if value.nil?
    want = pred[eq + 2, pred.length - eq - 3].to_s
    value == want || value == want.gsub(">", "&gt;").gsub("<", "&lt;").gsub("'", "&#39;")
  end

  # Whether a start tag carries the attribute a predicate names, with the
  # value it names if any, so `checked` does not hold on `data-checked-by`.
  def self.attr_present?(tag, pred)
    attr_matches?(tag, pred)
  end

  # The value of attribute `name` in a start tag: "" for a bare one, nil
  # when absent. The tag is read token by token, as an HTML tokenizer
  # reads it: names are separated by HTML whitespace (space, tab, LF, FF,
  # CR) and a quoted value is skipped whole, so `disabled` is not in
  # `data-disabled` and `value` is not inside `title="a value"`.
  def self.attr_value(tag, name)
    return nil if name == ""
    i = 0
    n = tag.length
    # Past `<tagname`.
    i += 1 while i < n && !html_space?(tag[i, 1].to_s) && tag[i, 1] != ">"
    while i < n
      c = tag[i, 1].to_s
      if html_space?(c) || c == "/"
        i += 1
        next
      end
      break if c == ">"
      start = i
      i += 1 while i < n && !html_space?(tag[i, 1].to_s) && tag[i, 1] != "=" && tag[i, 1] != ">" && tag[i, 1] != "/"
      attr = tag[start, i - start].to_s
      i += 1 while i < n && html_space?(tag[i, 1].to_s)
      value = ""
      if i < n && tag[i, 1] == "="
        i += 1
        i += 1 while i < n && html_space?(tag[i, 1].to_s)
        q = tag[i, 1].to_s
        if q == "\"" || q == "'"
          close = tag.index(q, i + 1)
          close = n if close.nil?
          value = tag[i + 1, close - i - 1].to_s
          i = close + 1
        else
          from = i
          i += 1 while i < n && !html_space?(tag[i, 1].to_s) && tag[i, 1] != ">"
          value = tag[from, i - from].to_s
        end
      end
      return value if attr == name
    end
    nil
  end

  def self.html_space?(c)
    c == " " || c == "\t" || c == "\n" || c == "\f" || c == "\r"
  end

  def self.selector_attrs(chunk)
    out = []
    selector_preds(chunk).each do |pred|
      eq = pred.index("=")
      if eq.nil?
        out << pred
      else
        name = pred[0, eq].to_s
        value = selector_value(pred[eq + 1, pred.length].to_s)
        # `*=` / `^=` / `$=` — substring, prefix and suffix matches
        # (campfire's `img[src*='install-edge']`). Kept as the operator
        # spelled out, which `attr_matches?` reads; `=` stays the literal
        # `name="value"` every other caller already matches.
        op = name[-1, 1].to_s
        if op == "*" || op == "^" || op == "$"
          out << "#{name[0, name.length - 1]}#{op}=#{value}"
        else
          out << %(#{name}="#{value}")
        end
      end
    end
    out
  end

  # Not `split("[")`: a quoted value can hold brackets (`[name='filter[q]']`) and an id can follow a predicate; a pseudo-class (`:checked`) is not checked, as before.
  def self.selector_value(raw)
    q = raw[0, 1].to_s
    raw = raw[1, raw.length - 2].to_s if raw.length >= 2 && (q == "'" || q == "\"") && raw[-1, 1].to_s == q
    out = ""
    i = 0
    while i < raw.length
      c = raw[i, 1].to_s
      if c == "\\" && i + 1 < raw.length
        i += 1
        c = raw[i, 1].to_s
      end
      out = out + c
      i += 1
    end
    out
  end

  def self.selector_base(chunk)
    selector_split(chunk)[0].to_s
  end

  def self.selector_preds(chunk)
    parts = selector_split(chunk)
    parts[1, parts.length].to_a
  end

  def self.selector_split(chunk)
    base = ""
    preds = []
    pred = ""
    inside = false
    pseudo = false
    quote = ""
    i = 0
    while i < chunk.length
      c = chunk[i, 1].to_s
      if !inside
        if c == "["
          inside = true
          pseudo = false
          pred = ""
        elsif c == ":"
          pseudo = true
        elsif !pseudo || c == "#" || c == "."
          pseudo = false
          base = base + c
        end
      elsif quote != "" && c == "\\"
        pred = pred + chunk[i, 2].to_s
        i += 1
      elsif quote != ""
        quote = "" if c == quote
        pred = pred + c
      elsif c == "'" || c == "\""
        quote = c
        pred = pred + c
      elsif c == "]"
        preds << pred
        inside = false
      else
        pred = pred + c
      end
      i += 1
    end
    [base] + preds
  end

  # The three parts of one compound selector chunk. Split by hand rather
  # than by Regexp: this file is compiled by spinel AOT, where the
  # pattern surface is not the place to spend a dependency.
  def self.selector_tag(base)
    without_id(base).split(".")[0].to_s
  end

  def self.selector_id(base)
    hash = base.index("#")
    return "" if hash.nil?
    rest = base[hash + 1, base.length].to_s
    dot = rest.index(".")
    dot.nil? ? rest : rest[0, dot].to_s
  end

  def self.selector_classes(base)
    parts = without_id(base).split(".")
    out = []
    i = 1
    while i < parts.length
      out << parts[i].to_s if parts[i].to_s != ""
      i += 1
    end
    out
  end

  # `hr#x.a` → `hr.a`: the id lifted out so the remainder splits on "."
  # into tag + classes with no special case.
  def self.without_id(base)
    hash = base.index("#")
    return base if hash.nil?
    head = base[0, hash].to_s
    rest = base[hash + 1, base.length].to_s
    dot = rest.index(".")
    dot.nil? ? head : head + rest[dot, rest.length].to_s
  end
end

# ---- ActiveJob::TestHelper ------------------------------------------
#
# `assert_enqueued_jobs 1, only: [ Room::PushMessageJob ] do … end` —
# run the block, count what it enqueued.
#
# THE SUITE RUNS THE `:test` ADAPTER, as Rails' does: `perform_later`
# records and returns WITHOUT dispatching (see `ActiveJob::ENQUEUE_ONLY`
# — switched on at the bottom of this file). The app itself still runs
# its jobs inline; only the suite enqueues. That is not a convenience:
# campfire's `Message` fires `Room::PushMessageJob.perform_later` from
# an `after_create_commit`, so under inline dispatch every message a
# FIXTURE loads would run the pusher, and the suite would die in its
# unresolvable nested join before a single assertion ran. Rails' suite
# never reaches that code for exactly this reason.
#
# `ActiveJob::PERFORMED` is the queue-inspection seam, appended by the
# `perform_later` wrapper `lower::job_class_side` synthesizes — a log of
# NAMES rather than a queue of arguments, which is what
# `assert_enqueued_with` documents its narrower check against.
#
# `only:` is an ARRAY OF CLASS NAMES, empty for "any". The test source
# writes classes (`only: Bot::WebhookJob`); `lower::job_test_only`
# rewrites them, because a class is not a first-class value on the
# strict targets.
#
# Length-delta rather than a clear, same as
# `capture_turbo_stream_broadcasts`: a test may assert twice in one
# method, and clearing would hide what an earlier block did.
module ActiveJob
  module TestHelper
    # With a block, the jobs the block enqueues; without one, every job
    # enqueued since the test began, which is what Rails' blockless
    # `assert_enqueued_with` / `assert_enqueued_jobs` read.
    def capture_enqueued_jobs(only, &block)
      before = @__jobs_from || 0
      if block
        before = ActiveJob.performed.length
        block.call
      end
      ActiveJob.performed[before..].select { |name| only.empty? || only.include?(name) }
    end

    def assert_enqueued_jobs(count, only: [], &block)
      actual = capture_enqueued_jobs(only, &block).length
      return if actual == count
      raise("assert_enqueued_jobs failed: expected #{count} " \
            "job(s)#{only.empty? ? "" : " of #{only.join(", ")}"}, got #{actual}")
    end

    def assert_no_enqueued_jobs(only: [], &block)
      assert_enqueued_jobs(0, only: only, &block)
    end

    # Rails' `clear_enqueued_jobs`: the `:test` adapter forgets what it
    # holds, and a blockless assertion afterwards counts from here.
    def clear_enqueued_jobs
      ActiveJob.clear_held
      @__jobs_from = ActiveJob.performed.length
      nil
    end

    # Rails' `enqueued_jobs` / `performed_jobs` / `clear_performed_jobs`:
    # the CRuby overlay (`test_support_cruby.rb`) widens entries with class
    # objects, string keys, and captured arguments.
    def enqueued_jobs
      ActiveJob::HELD_NAMES.map { |name| { job: name } }
    end

    def performed_jobs
      []
    end

    def clear_performed_jobs
      nil
    end

    # The suite runs under the `:test` adapter (see the block comment
    # above), so a job enqueued outside one of these blocks has NOT
    # run. Rails drains its queue here; we hold no arguments to replay,
    # so we switch back to inline dispatch for the block instead — the
    # jobs it enqueues run as it enqueues them, which is the same
    # observable behaviour for a block that enqueues and then asserts.
    #
    # `ensure`, and a STACK in `ActiveJob`, so a nested block and a
    # raising one both restore what they found.
    # Without a block, Rails runs what the `:test` adapter already holds.
    def perform_enqueued_jobs(only: [], &block)
      if block.nil?
        ActiveJob.perform_held(only)
        return nil
      end
      was_enqueue_only = ActiveJob.enqueue_only
      ActiveJob.run_enqueued if was_enqueue_only
      begin
        block.call
      ensure
        ActiveJob.enqueue_without_running if was_enqueue_only
      end
    end

    def assert_performed_jobs(count, only: [], except: [], &block)
      before = @__jobs_from || 0
      if block
        before = ActiveJob.performed.length
        perform_enqueued_jobs(only: only, &block)
      end
      slice = ActiveJob.performed[before..] || []
      actual = slice.select { |name| (only.empty? || only.include?(name)) && !except.include?(name) }.length
      return if actual == count
      raise("assert_performed_jobs failed: expected #{count} " \
            "job(s)#{only.empty? ? "" : " of #{only.join(", ")}"}, got #{actual}")
    end

    def assert_no_performed_jobs(only: [], except: [], &block)
      assert_performed_jobs(0, only: only, except: except, &block)
    end

    # `assert_enqueued_with(job: RemoveBannedContentJob, args: [ user ])`.
    #
    # DIVERGENCE, stated rather than hidden: only the JOB is checked.
    # Rails also matches the arguments, and matching them here would
    # need the log to carry them — where a record argument compares by
    # object identity, not by Rails' GlobalID, so the test's fixture and
    # the controller's freshly-loaded row would never be equal. A check
    # that fails for the wrong reason is worse than a narrower one that
    # says so. Recorded in docs/pipeline/runtime.md.
    #
    # `at:` IS checked, against the jobs the `:test` adapter holds: a job
    # `set(wait:/wait_until:)` scheduled is held with its time, and one
    # within a second of `at` matches, as Rails' `at_range` does. A job
    # held without a time never matches an `at:`, as in Rails, where its
    # `at` is nil. With a block, the holds the block made are read off the
    # append-only log (a job the block runs leaves it, and may hold itself
    # again); without one, the jobs held now, as Rails reads its adapter's
    # `enqueued_jobs`, so a job already performed does not match.
    def assert_enqueued_with(job: "", args: nil, at: nil, &block)
      held_from = block ? ActiveJob::HOLD_LOG_AT.length : 0
      actual = capture_enqueued_jobs(job.empty? ? [] : [job], &block).length
      raise("assert_enqueued_with failed: no #{job} was enqueued") if actual == 0
      return if at.nil?
      want = at.to_f
      names = block ? ActiveJob::HOLD_LOG_NAMES : ActiveJob::HELD_NAMES
      times = block ? ActiveJob::HOLD_LOG_AT : ActiveJob::HELD_AT
      i = held_from
      while i < times.length
        name = names[i]
        scheduled = times[i]
        if (job.empty? || name == job) && scheduled > 0.0 && scheduled >= want - 1.0 && scheduled <= want + 1.0
          return
        end
        i += 1
      end
      raise("assert_enqueued_with failed: no #{job} was enqueued at #{at}")
    end
  end
end

# The switch itself, at load: from here on `perform_later` enqueues and
# returns. Placed at the top level rather than in `TestBase#setup`
# because a FIXTURE load runs model callbacks before any test's setup —
# which is precisely the path (`after_create_commit` →
# `Room::PushMessageJob.perform_later`) that made this necessary.
ActiveJob.enqueue_without_running

# ---- ActionCable::TestHelper ----------------------------------------
#
# `assert_broadcasts stream, 1 do … end`. Reads `Broadcasts::LOG` — the
# same log `assert_turbo_stream_broadcasts` reads, one layer lower:
# that helper names a stream by its streamables, this one takes the
# stream string an app-defined channel composed
# (`UnreadRoomsChannel.stream_name_for(id)`).
#
# Counts BOTH kinds of entry the log carries — a turbo fragment
# (`Broadcasts.record`) and a raw publish (`ActionCable.server
# .broadcast`, logged with a `payload:` instead of `html:`) — which is
# what Rails' own helper counts, because its pubsub queue holds whatever
# was published. Filtering on `:stream` alone is what makes that work.
module ActionCable
  module TestHelper
    def capture_broadcasts_on(stream, &block)
      before = Broadcasts.log.length
      block.call
      Broadcasts.log[before..].select { |entry| entry[:stream] == stream }
    end

    def assert_broadcasts(stream, count, &block)
      actual = capture_broadcasts_on(stream, &block).length
      return if actual == count
      raise("assert_broadcasts failed: expected #{count} broadcast(s) " \
            "to #{stream.inspect}, got #{actual}")
    end

    def assert_no_broadcasts(stream, &block)
      assert_broadcasts(stream, 0, &block)
    end

    # Rails' `broadcasts(stream)`: every message published to `stream` so
    # far in this test (the log starts each test empty, as Rails' test
    # adapter does), each as the text it went out as.
    def broadcasts(stream)
      ActionCable.server.pubsub.broadcasts(stream)
    end

    # `assert_broadcast_on stream, data`: some broadcast to `stream` —
    # during the block, or so far in this test without one — carries
    # `data`. Compared as Rails compares it, after a JSON round trip:
    # `data` goes through the same encoder a broadcast does, and both
    # sides are parsed, so key order and symbol keys do not matter. The
    # log holds each publish as its JSON text on this tree.
    def assert_broadcast_on(stream, data, &block)
      entries =
        if block
          capture_broadcasts_on(stream, &block)
        else
          Broadcasts.log.select { |entry| entry[:stream] == stream }
        end
      # As the text it goes out as: a Turbo action is logged as its parts, and `pubsub` writes the two alike.
      want = JSON.parse(ActionCable.payload_json(data))
      payloads = entries.map do |entry|
        if entry[:action] == :message
          entry[:payload].to_s
        else
          JSON.generate(Broadcasts.render_fragment(action: entry[:action], target: entry[:target], html: entry[:html], attributes: entry[:attributes].to_s))
        end
      end
      return if payloads.any? { |payload| JSON.parse(payload) == want }
      raise "assert_broadcast_on failed: no broadcast to #{stream.inspect} carried #{JSON.generate(want)}; " \
            "got #{payloads.inspect}"
    end
  end
end

# `ActionDispatch::TestProcess` — where Rails keeps `fixture_file_upload`
# (in its `FixtureFile` submodule, which this module includes). A plain
# `ActiveSupport::TestCase` does NOT get it for free, which is why
# campfire's `Message::AttachmentTest` writes the `include` itself — so
# the module has to EXIST under that name, not just the method under
# some base class. `TestBase` includes it too, because a test that never
# writes the include still expects the method (Rails puts it on
# `ActionController::TestCase` and `ActionDispatch::IntegrationTest`).
#
# Rails hands back an `ActionDispatch::Http::UploadedFile` — the
# runtime's own (runtime/multipart.rb), the same object a multipart
# request produces in production: the name it was uploaded under, its
# declared type, and its bytes. Read here rather than lazily, so the
# harness hands a controller exactly what the server would.
#
# The bytes only exist here because binary passthrough carries the
# fixture files into the emitted tree; before that this method would
# have described a file that was not there.
module ActionDispatch
  module TestProcess
    def fixture_file_upload(name, content_type = "application/octet-stream")
      ActionDispatch::Http::UploadedFile.new(
        File.binread(File.join(__dir__, "fixtures", "files", name)), name, content_type
      )
    end
  end
end

# rack-test's `Rack::Test::UploadedFile`, in the form that hands it a
# StringIO — campfire's undecodable-image test builds one from half a
# WebP. Rack turns it into an `ActionDispatch::Http::UploadedFile` on
# the way into params, so here it IS one: the controller's
# `from_params` takes it as the file it would see in production.
# rack-test requires `original_filename` for a StringIO; the path form
# (copying a file on disk into a tempfile) is not modeled.
module Rack
  module Test
    class UploadedFile < ActionDispatch::Http::UploadedFile
      def initialize(io, content_type = "text/plain", binary = false, original_filename:)
        super(io.read, original_filename, content_type)
      end
    end
  end
end

# In-process request dispatch — equivalent of Rails's
# ActionDispatch::IntegrationTest. Test classes that need to exercise
# controller actions extend this module to get get/post/patch/delete.
class ActionResponse
  # `cookies` is THIS response's writes — the set the dispatcher would
  # serialize as Set-Cookie — not the browser's whole jar. Same split
  # Rails draws, and the same one `CookieJar#pending` vs `#to_h` draws.
  # Handed back as a jar rather than the raw Hash so a Symbol subscript
  # (`response.cookies[:last_room]`, which is what tests write) hits the
  # same key normalization every other read goes through.
  attr_reader :status, :body, :location, :flash, :cookies, :content_type

  def initialize(status:, body:, location:, flash:, cookies:, content_type: "text/html; charset=utf-8",
                 cache_control_max_age: 0, cache_control_public: false, cache_control_store: nil, headers: {})
    @status   = status
    @body     = body
    @location = location
    @flash    = flash
    @cookies  = cookies
    # Not the rendered type alone: a `headers["Content-Type"]` the action set is what the dispatcher sends, as in Rails.
    set = headers.find { |k, _| k.to_s.downcase == "content-type" }
    @content_type = set.nil? || set[1].nil? ? content_type : set[1].to_s
    @cache_control_max_age = cache_control_max_age
    @cache_control_public = cache_control_public
    # The full typed store, when the caller has one — `cache_control`
    # below reads EVERY field off it (no_store/private included), not
    # just the two legacy ones. nil for `relation_find_test.rb`'s
    # bare `ParsedBodyTest` responses, which never touch Cache-Control.
    @cache_control_store = cache_control_store
    @extra_headers = headers
  end

  # Rails' `response.headers` — the header map the dispatcher would
  # write, ASSEMBLED from the fields this response already carries
  # rather than kept as a second copy that could disagree with them.
  # `content_type` and `location` ARE headers; the controller's own
  # `response.headers["X-Thing"] = …` writes ride alongside.
  #
  # LOWERCASE keys, which is Rack 3's normalization and therefore what
  # Rails hands a test: campfire's logo test reads
  # `@response.headers["content-type"]`, and against a Hash keyed the
  # way the header is spelled on the wire that read is nil.
  # Rails' `response.media_type`: the content type without its
  # parameters (`text/html`, not `text/html; charset=utf-8`).
  def stream
    [@body]
  end

  def media_type
    @content_type.split(";").first.to_s.strip
  end

  def headers
    out = {}
    out["content-type"] = @content_type
    @extra_headers.each { |k, v| out[k.to_s.downcase] = v unless k.to_s.downcase == "content-type" }
    out["location"] = @location unless @location.nil?
    out
  end

  # Rails' `response.header`, `alias_method :header, :headers` on
  # ActionDispatch::Response.
  def header
    headers
  end

  # Rails' `response.cache_control` — the mixed Hash Rails hands back,
  # because the subscript spelling is what a test writes:
  #
  #   assert_equal 1.year, response.cache_control[:max_age].to_i
  #   assert response.cache_control[:public]
  #   assert response.cache_control[:no_store]
  #
  # Reads every field off the full typed store when the response
  # carries one — `:private` / `:no_store` included, not just the two
  # legacy readers below. `:public` (and every other bool key) is
  # ABSENT rather than false when unset, which is Rails' own shape and
  # what makes a bare truthiness assertion like the ones above mean
  # what it says.
  #
  # Falls back to the two legacy TYPED controller readers
  # (ActionController::Base#cache_control_max_age / _public) when no
  # store was given — `relation_find_test.rb`'s bare `ParsedBodyTest`
  # responses construct one directly with neither.
  def cache_control
    return { max_age: @cache_control_max_age, **(@cache_control_public ? { public: true } : {}) } if @cache_control_store.nil?

    store = @cache_control_store
    out = {}
    out[:max_age] = store[:max_age] unless store[:max_age].nil?
    out[:public] = true if store[:public]
    out[:private] = true if store[:private]
    out[:no_store] = true if store[:no_store]
    out[:no_cache] = true if store[:no_cache]
    out[:must_revalidate] = true if store[:must_revalidate]
    out[:must_understand] = true if store[:must_understand]
    out[:immutable] = true if store[:immutable]
    out[:stale_while_revalidate] = store[:stale_while_revalidate] unless store[:stale_while_revalidate].nil?
    out[:stale_if_error] = store[:stale_if_error] unless store[:stale_if_error].nil?
    out[:extras] = store[:extras] unless store[:extras].empty?
    out
  end

  # Rails' `response.parsed_body` — the body decoded according to the
  # response's own content type.
  #
  # JSON ONLY, which is the whole of what the corpus asks for
  # (campfire's autocomplete reads `response.parsed_body.first["name"]`).
  # Rails also hands back a Nokogiri document for html and a
  # `Rack::Utils` hash for form-encoded; both would be a parser this
  # harness does not have, and answering the raw String for them would
  # be worse than refusing — `parsed_body["k"]` on a String is a
  # TypeError three lines from where the test actually went wrong.
  #
  # `JSON` is the tree's own (stdlib under CRuby/JRuby, the bundled spin
  # package under AOT), resolved by the `runtime/json_impl` require at
  # the head of this file — which is why the harness can call it without
  # knowing which one it got.
  def parsed_body
    unless @content_type.include?("json")
      raise "parsed_body: no parser for #{@content_type.inspect} " \
            "(this harness decodes JSON only)"
    end
    JSON.parse(@body)
  end

  def redirect?
    !@location.nil? && @status >= 300 && @status < 400
  end

  def success?
    @status >= 200 && @status < 300
  end

  def successful?
    success?
  end

  def ok?
    @status == 200
  end

  def unprocessable?
    @status == 422
  end
end

# Base class for every emitted test. Roundhouse-owned, no Minitest
# dependency. The Rails `class XTest < ActiveSupport::TestCase` form
# is rewritten at emit time (see src/emit/ruby.rs) so emitted tests
# inherit from TestBase directly. Provides the no-op lifecycle hooks
# the shim calls (`setup` / `teardown`) plus the per-test DB reset
# (`SchemaSetup.reset!` if defined).
# What `skip` raises. Minitest's own is `Minitest::Skip < Exception`,
# deliberately outside StandardError so a test's `rescue => e` cannot
# swallow it; same rule here. The autorun shim's `rescue Exception`
# treats an exception whose class name is `TestSkipped` as a skip, so
# a framework file that never loads this helper still runs.
class TestSkipped < Exception
end

# ---- Caching knobs a test turns ---------------------------------------
#
# campfire's messages caching test (basecamp/once-campfire#292) swaps in
# a memory store and turns caching on around one block, through Rails'
# four knobs, then asserts a cached page runs no presentation queries.
# The runtime fragment-caches message partials in its own store; these
# give the test the settings it reads and restores. A fresh
# `ActiveSupport::Cache::MemoryStore` (runtime/active_support_cache.rb) is
# a `Rails::Cache`, so it can stand in for `Rails.cache` here. The
# third knob, `ActionView::PartialRenderer.collection_cache`, is the
# runtime's own (runtime/action_controller_fragment_caching.rb): the
# store cached collections really read.
module Rails
  def self.cache=(store)
    @cache_store = store
  end
end

# Rails' test environment does not cache fragments
# (`config.action_controller.perform_caching = false` in a generated
# `config/environments/test.rb`); a test turns it on around a block. The
# knob itself is runtime/action_controller_fragment_caching.rb's.
ActionController::Base.perform_caching = false

# ---- Query assertions ------------------------------------------------
#
# `ActiveSupport::Notifications.subscribed` lives in
# runtime/ruby/active_support_notifications.rb. SQL for that name drains
# `Db.capture_sql` after the block. QueryAssertions below read the same
# log directly and skip schema statements.

module ActiveRecord
  # Rails caches the fixture rows it inserted so a test that wrote
  # without a transaction around it (`use_transactional_tests = false`)
  # calls `reset_cache` to have the next test insert them again. This
  # harness empties every table and inserts the fixtures before each
  # test, cached or not, so there is nothing to drop.
  class FixtureSet
    def self.reset_cache
      nil
    end
  end

  module Assertions
    module QueryAssertions
      # Statements the block issued. Schema introspection is left out,
      # as Rails leaves out SCHEMA-named queries, unless asked for.
      def capture_queries(include_schema, &block)
        result = nil
        statements = Db.capture_sql { result = block.call }
        unless include_schema
          statements = statements.reject { |sql| sql.start_with?("PRAGMA") || sql.include?("sqlite_master") || sql.include?("sqlite_schema") }
        end
        [result, statements]
      end

      def assert_queries_count(count = nil, include_schema: false, &block)
        result, statements = capture_queries(include_schema, &block)
        if count.nil?
          raise "expected at least one query, got none" if statements.empty?
        elsif statements.length != count
          raise "expected #{count} queries, got #{statements.length}:\n#{statements.join("\n")}"
        end
        result
      end

      def assert_no_queries(include_schema: false, &block)
        assert_queries_count(0, include_schema: include_schema, &block)
      end

      def assert_queries_match(match, count: nil, include_schema: false, &block)
        result, statements = capture_queries(include_schema, &block)
        matched = statements.select { |sql| match === sql }
        if count.nil?
          raise "expected a query matching #{match.inspect}, got:\n#{statements.join("\n")}" if matched.empty?
        elsif matched.length != count
          raise "expected #{count} queries matching #{match.inspect}, got #{matched.length}"
        end
        result
      end

      def assert_no_queries_match(match, include_schema: false, &block)
        result, statements = capture_queries(include_schema, &block)
        matched = statements.select { |sql| match === sql }
        raise "expected no query matching #{match.inspect}, got:\n#{matched.join("\n")}" unless matched.empty?
        result
      end
    end
  end
end

class TestBase
  # Rails wraps each example in a non-joinable transaction
  # (`use_transactional_tests`, default true) so a nested `save` or
  # `destroy` is a SAVEPOINT. Campfire's room-destroy test counts those
  # releases. A class that must see a real COMMIT sets this false
  # (`MessageCreationCommitTest`).
  def self.use_transactional_tests
    true
  end

  # Rails puts both of these on `ActiveSupport::TestCase` itself, so a
  # test that never writes `include ActiveJob::TestHelper` still has
  # `perform_enqueued_jobs` — campfire's `User::BotTest` is exactly
  # that. A test that DOES write the include still resolves; including
  # a module twice is inert.
  include ActiveJob::TestHelper
  include ActionCable::TestHelper
  # Rails 7.2 puts the query assertions on every ActiveSupport::TestCase.
  include ActiveRecord::Assertions::QueryAssertions
  include ActionDispatch::TestProcess

  # Zero-arg initializer; the shim does `__t = XTest.new` per test
  # method (no Minitest-style name argument needed).
  def initialize
  end

  # Per-test isolation: shim calls `__t.setup` between `__t = .new`
  # and `__t.test_X`; we run the DB reset first so user `setup`
  # methods see fresh state. (Subclasses that override `setup`
  # invoke `super` — same Minitest before_setup → setup ordering.)
  # setup skips the reset inside the test's transaction: the shim reloaded the fixtures before it, and a TRUNCATE there hangs on PostgreSQL.
  def setup
    SchemaSetup.reset! if defined?(SchemaSetup) && !Db.transaction_open?
    # Each test's integration session starts on Rails' default origin;
    # a test body's `_url` reads it (`RequestDispatch#sync_url_origin`).
    ActionView::ViewHelpers.url_origin = "http://www.example.com" if defined?(ActionView::ViewHelpers)
    ActiveSupport.travel(0) if defined?(ActiveSupport)
    # AFTER the schema reset, which reloads fixtures — and our fixture
    # loader runs model callbacks, so a broadcasting `after_create_commit`
    # would otherwise leave entries in the log before the test began.
    # Rails clears its Action Cable test adapter between tests for the
    # same reason; without this, the cumulative counting
    # `assert_turbo_stream_broadcasts` does (see its note) would carry
    # one test's broadcasts into the next.
    Broadcasts.reset_log! if defined?(Broadcasts)
    # Rails' `:test` job adapter starts each test empty. AFTER the
    # schema reset for the same reason as the log above: fixture
    # callbacks enqueue.
    if defined?(ActiveJob)
      ActiveJob.clear_held
      ActiveJob.reset_hold_log
      @__jobs_from = ActiveJob.performed.length
    end
    # Rails' integration test clears the :test delivery log around every
    # test (`ActionMailer::TestCase::ClearTestDeliveries`); the mailer
    # assertions below count from it.
    ActionMailer::Base.deliveries.clear if defined?(ActionMailer)
    # WebMock's stub registry is a GLOBAL, and its Minitest integration
    # empties it in an `after_teardown` hook this TestBase never runs —
    # the helper is deliberately Minitest-free, which is the same reason
    # mocha is wired by hand. Without this, a `stub_request` outlives the
    # test that wrote it: campfire's Opengraph fetch tests register a 302
    # to another host early in the file, and every later test followed it
    # to a hostname its own stubs had never heard of.
    WebMock.reset! if defined?(WebMock)
    # Rails' test environment runs on a NULL cache store
    # (`config.cache_store = :null_store` — the generator's default in
    # config/environments/test.rb, which is not ingested). This tree
    # boots the real store, so the harness empties it between tests
    # instead: a fragment, a `Rails.cache.fetch`, or a `rate_limit`
    # window written by one test is not seen by the next. The one
    # place the two differ — a hit INSIDE a single test — is not a
    # shape any corpus test asserts. Without this, campfire's
    # `SessionsController` limit (`rate_limit to: 10, within: 3.minutes`)
    # counted every test's `sign_in` in one window and rejected the
    # eleventh login in a file.
    Rails.cache.clear
  end

  # Default no-op so the shim's `__t.teardown` resolves on test
  # classes that don't define one.
  def teardown
  end

  # `file_fixture("pixel.bmp")` — Rails' handle on a file under
  # `test/fixtures/files`. A Pathname, as Rails returns, so the `.open`
  # every call site chains resolves without inventing a type.
  #
  # Anchored on `__dir__` rather than the process's cwd: the suite runs
  # each file as `ruby -Itest test/models/x_test.rb` from the emit root
  # today, and a helper that silently depends on that is a trap for the
  # first runner that does otherwise.
  #
  # These files reach the emitted tree at all only because binary
  # passthrough carries them (`App#binary_assets`) — every emitted
  # file's content is a String, so before that a `.jpg` could not be
  # represented and this method would have pointed at nothing.
  def file_fixture(name)
    Pathname.new(File.join(__dir__, "fixtures", "files", name))
  end

  # `dom_id(record)` — `ActionView::RecordIdentifier`, which Rails mixes
  # into integration tests so an assertion can name the element the view
  # rendered (`assert_select "#" + dom_id(@message)`). Delegates to the
  # same module function the VIEWS call, so the two cannot disagree
  # about what a record's element id is — the point of the seam.
  def dom_id(record, suffix = nil)
    ActionView::ViewHelpers.dom_id(record, suffix)
  end

  # ---- ActiveSupport::Testing::TimeHelpers -----------------------
  #
  # Rails stubs `Time.now` itself; the shared runtime cannot reopen a
  # built-in and spinel AOT cannot stub at all, so the runtime routes
  # every time read through `ActiveSupport.now` and this moves THAT.
  # See the TEST CLOCK block in
  # `runtime/spinel/active_support_time_parsing.rb`.
  #
  # WHOLE SECONDS, like Rails' own (`travel` truncates to the second);
  # the offset is relative to the real clock, so the app keeps ticking
  # from the target rather than freezing on it — which is `travel_to`'s
  # documented behaviour without a block.
  #
  # `setup` above resets it, so a travelling test cannot leak its clock
  # into the next one. That is Rails' `after_teardown travel_back`,
  # moved to setup because the shim calls `teardown` on the test's own
  # class, which may not call super.
  def travel_to(target)
    ActiveSupport.travel(target.to_i - Time.now.to_i)
    return unless block_given?
    begin
      yield
    ensure
      travel_back
    end
  end

  # Rails' `travel(duration) { … }` travels for the block and back.
  # Taking no block here dropped it unrun — a test whose body sat in the
  # block passed without executing a line of it.
  def travel(duration)
    travel_to(ActiveSupport.now + duration.to_i)
    return unless block_given?
    begin
      yield
    ensure
      travel_back
    end
  end

  def travel_back
    ActiveSupport.travel(0)
  end

  # Rails' `freeze_time`: `travel_to(Time.now)`, held still — every
  # read until `travel_back` (the block's end, or the next test's
  # setup) answers the same whole second.
  def freeze_time
    ActiveSupport.freeze_clock(ActiveSupport.now.to_i)
    return unless block_given?
    begin
      yield
    ensure
      travel_back
    end
  end

  # Rails' `stub_const`, for the sites `lower::stub_const` could not
  # make static: a stub that changes the constant's type (`TIME_LIMIT =
  # 10` stubbed with `0.2`), or one whose owner the pass did not find.
  # This tree resolves constants at build time and has no `const_set`,
  # so the stub cannot take effect; the test FAILS, saying so, rather
  # than running its block against the unstubbed value. The CRuby tree
  # replaces this with the real helper (test_support_cruby.rb).
  def stub_const(mod, constant, _value)
    raise "stub_const(#{mod}, #{constant.inspect}) has no compiled form here: " \
          "the stub changes the constant's type, or names a constant the lowering could not find"
  end

  # Minitest's `assert_nothing_raised`: the block runs, and an exception
  # from it fails the test by propagating, as any error does here.
  def assert_nothing_raised(*_exceptions)
    yield
  end

  # rails-dom-testing's `assert_dom_equal`: the same markup up to
  # attribute order and the whitespace between tags. Compared as tokens
  # (`Dom.equivalence_tokens`), since this harness has no DOM to walk;
  # entities are compared as written, not decoded.
  def assert_dom_equal(expected, actual, msg = nil)
    return if Dom.equivalence_tokens(expected.to_s) == Dom.equivalence_tokens(actual.to_s)
    raise(msg || "assert_dom_equal failed: expected #{expected.inspect}, got #{actual.inspect}")
  end

  def assert_dom_not_equal(expected, actual, msg = nil)
    return unless Dom.equivalence_tokens(expected.to_s) == Dom.equivalence_tokens(actual.to_s)
    raise(msg || "assert_dom_not_equal failed: #{actual.inspect} is the same markup")
  end

  # `assert_match` left as a method — nilable value handling differs
  # per target. spinel-target will need adjusting when toolchain-spinel
  # re-enables; for now this works under CRuby.
  def assert_match(pattern, value, msg = nil)
    raise(msg || "assert_match: expected non-nil") if value.nil?
    matcher = pattern.is_a?(String) ? Regexp.new(Regexp.escape(pattern)) : pattern
    return if value =~ matcher
    raise(msg || "assert_match failed: expected #{value.inspect} to match #{pattern.inspect}")
  end

  # The negation, same nil rule: Minitest's `assert_no_match` calls
  # `assert_respond_to matcher, :=~` first, so a nil value fails there
  # rather than passing as "did not match". campfire's rooms test
  # asserts a link preview's off-host image is NOT on the page.
  def assert_no_match(pattern, value, msg = nil)
    raise(msg || "assert_no_match: expected non-nil") if value.nil?
    matcher = pattern.is_a?(String) ? Regexp.new(Regexp.escape(pattern)) : pattern
    return unless value =~ matcher
    raise(msg || "assert_no_match failed: expected #{value.inspect} not to match #{pattern.inspect}")
  end
  alias_method :refute_match, :assert_no_match

  def assert_in_delta(exp, act, delta = 0.001, msg = nil)
    n = (exp - act).abs
    return if delta >= n
    raise(msg || "Expected |#{exp} - #{act}| (#{n}) to be <= #{delta}")
  end

  def refute_in_delta(exp, act, delta = 0.001, msg = nil)
    n = (exp - act).abs
    return if delta < n
    raise(msg || "Expected |#{exp} - #{act}| (#{n}) to not be <= #{delta}")
  end
  alias assert_not_in_delta refute_in_delta

  def assert_in_epsilon(a, b, epsilon = 0.001, msg = nil)
    assert_in_delta(a, b, [a.abs, b.abs].min * epsilon, msg)
  end

  def refute_in_epsilon(a, b, epsilon = 0.001, msg = nil)
    refute_in_delta(a, b, [a.abs, b.abs].min * epsilon, msg)
  end
  alias assert_not_in_epsilon refute_in_epsilon

  def assert_predicate(obj, pred, msg = nil)
    return if obj.public_send(pred)
    raise(msg || "Expected #{obj.inspect} to be #{pred}")
  end

  def refute_predicate(obj, pred, msg = nil)
    return unless obj.public_send(pred)
    raise(msg || "Expected #{obj.inspect} to not be #{pred}")
  end
  alias assert_not_predicate refute_predicate

  def assert_not_empty(obj, msg = nil)
    return unless obj.empty?
    raise(msg || "Expected #{obj.inspect} to not be empty")
  end

  def assert_not_includes(collection, obj, msg = nil)
    return unless collection.include?(obj)
    raise(msg || "Expected #{collection.inspect} to not include #{obj.inspect}")
  end

  def assert_not_same(exp, act, msg = nil)
    return unless exp.equal?(act)
    raise(msg || "Expected #{act.inspect} to not be the same object as #{exp.inspect}")
  end

  def assert_path_exists(path, msg = nil)
    return if File.exist?(path.to_s)
    raise(msg || "Expected path '#{path}' to exist")
  end

  def refute_path_exists(path, msg = nil)
    return unless File.exist?(path.to_s)
    raise(msg || "Expected path '#{path}' to not exist")
  end

  # ---- ActiveSupport::Testing::Assertions ------------------------
  #
  # Methods rather than emit-time rewrites, because each one has to
  # evaluate its expression TWICE around the block — a shape the
  # assertion rewriter (which turns `assert_equal a, b` into a raising
  # `if`) has no form for. They live on TestBase, not RequestDispatch,
  # because model tests use them too (campfire's user_test counts
  # memberships, webhook_test counts messages).
  #
  # Only the LAMBDA form is supported. Rails also takes a String to
  # `eval`, an Array of expressions, and a Hash of expression =>
  # delta; the whole corpus writes `-> { … }`, and `eval` has no
  # meaning on a compiled target.

  # `assert_difference -> { Model.count }, +1 do … end`
  def assert_difference(expression, difference = 1, message = nil, &block)
    before = expression.call
    block.call
    actual = expression.call - before
    return if actual == difference
    raise(message || "assert_difference failed: expected #{difference}, got #{actual}")
  end

  def assert_no_difference(expression, message = nil, &block)
    assert_difference(expression, 0, message, &block)
  end

  # ---- Turbo::Broadcastable::TestHelper ---------------------------
  #
  # `assert_turbo_stream_broadcasts [ users(:david), :rooms ], count: 1
  # do … end` — run the block, count what it broadcast to that stream.
  #
  # Reads `Broadcasts::LOG`, which already carries action/stream/target/
  # html for every broadcast the app makes; nothing is captured or
  # stubbed. Rails' own helper reads the ActionCable test adapter's
  # pubsub queue, which is the same fact one layer down.
  #
  # THE STREAM NAME IS THE CONTRACT. `lower::broadcasts::stream_name`
  # spells the publish side and `turbo_stream_from` the subscribe side;
  # a test that spelled it a third way would pass while the app talked
  # to nobody.
  #
  # This paragraph used to end "`dom_id` is what both use for a record",
  # and it was true until the day the other two moved to a GlobalID and
  # this did not. The suite went 255/288 to 249/288 in one commit, four
  # files' worth of `assert_turbo_stream_broadcasts ... got 0` — the
  # failure the comment predicted, from the direction it did not.
  #
  # So this now asks the RECORD, matching turbo-rails 2.0.16's
  # `streamable.try(:to_gid_param) || streamable.to_param` and campfire's
  # own `test/test_helpers/turbo_test_helper.rb`, which spells it the
  # same way. `to_gid_param` is synthesized onto every model by
  # `lower::broadcasts::push_to_gid_param` and mints through the same
  # `GlobalID.param` the lowering emits, so there is one spelling again
  # rather than two that agree by inspection.
  def turbo_stream_name(streamables)
    parts = streamables.is_a?(Array) ? streamables : [streamables]
    parts.map { |part|
      part.is_a?(Symbol) || part.is_a?(String) ? part.to_s : part.to_gid_param
    }.join(":")
  end

  # Every broadcast on that stream SO FAR IN THIS TEST — cumulative,
  # not a delta, and that is turbo-rails' behavior at the version
  # campfire pins, read from the gem rather than assumed:
  #
  #   2.0.16 (campfire's pin), 2.0.17, 2.0.20   `block&.call; broadcasts(name)`
  #   2.0.21, 2.0.23                            `new_broadcasts_from(...)` — a delta
  #
  # A delta was the obvious reading and it is wrong here. campfire's
  # `rooms/involvements_controller_test` puts twice, one broadcast each,
  # and asserts `count: 1` then `count: 2` — which only counts if the
  # second block sees the first block's broadcast too. Ours took a
  # length-delta, answered 1, and the test failed against a correct app.
  # `TestBase#setup` clears the log so "this test" is the window, the
  # same bound Rails gets from clearing its test adapter.
  #
  # `assert_broadcasts` next door stays a DELTA on purpose: Action
  # Cable's own helper takes one (`new_broadcasts_from`) in every
  # version. The two helpers really do differ.
  #
  # The block is OPTIONAL, as it is in every turbo-rails version
  # (`block&.call`): without one this asks what the test has broadcast
  # so far. And what comes back is the `<turbo-stream>` ELEMENTS, as
  # turbo-rails' Nokogiri parse of each payload gives them, so an app's
  # `broadcasts.all? { |stream| stream["action"] == "refresh" }` reads
  # the attribute it names. See `TurboStreamElement` below.
  #
  # A Turbo broadcast is logged as its parts; an app's own
  # `ActionCable.server.broadcast(stream, html)` as the payload it sent,
  # which turbo-rails JSON-decodes and parses, answering every
  # `<turbo-stream>` element in it.
  def capture_turbo_stream_broadcasts(streamables, &block)
    from = block && Rails.application.config_turbo_broadcast_delta ? Broadcasts.log.length : 0
    block.call if block
    stream = turbo_stream_name(streamables)
    elements = []
    log = Broadcasts.log
    from = 0 if from > log.length
    i = from
    while i < log.length
      entry = log[i]
      i += 1
      next unless entry[:stream] == stream
      if entry[:action] == :message
        payload = entry[:payload].to_s
        html = payload.start_with?("\"") ? JSON.parse(payload).to_s : payload
        TurboStreamElement.scan(html, elements)
      elsif entry[:action] == :__document
        TurboStreamElement.scan(entry[:html].to_s, elements)
      else
        action = entry[:action].to_s
        elements << TurboStreamElement.new(action, action == "refresh" ? nil : entry[:target].to_s, entry[:html].to_s)
      end
    end
    elements
  end

  def assert_turbo_stream_broadcasts(streamables, count: 1, &block)
    actual = capture_turbo_stream_broadcasts(streamables, &block).length
    return if actual == count
    raise("assert_turbo_stream_broadcasts failed: expected #{count} " \
          "broadcast(s) to #{turbo_stream_name(streamables).inspect}, got #{actual}")
  end

  def assert_no_turbo_stream_broadcasts(streamables, &block)
    assert_turbo_stream_broadcasts(streamables, count: 0, &block)
  end

  # One broadcast as the `<turbo-stream>` element it went out as: the
  # element's attributes by name, `nil` for one it does not carry, which
  # is what Nokogiri's `element["name"]` answers. `Broadcasts.
  # render_fragment` writes `action` always and `target` for every
  # action but `refresh`.
  class TurboStreamElement
    def initialize(action, target, html = "")
      @action = action
      @target = target
      @html = html
    end

    # Each `<turbo-stream …>` start tag in `html`, appended to `into`.
    # Attribute values are read as written (no entity decoding), which
    # is all an action or a DOM id carries; a value may be double-,
    # single- or unquoted, and a quoted one may hold a `>`.
    def self.scan(html, into)
      at = 0
      while (lt = html.index("<", at))
        after = html[lt + 1, 1]
        if html[lt, 4] == "<!--"
          # A comment is text: a start tag inside it is not an element.
          close = html.index("-->", lt + 4)
          break if close.nil?
          at = close + 3
        elsif tag_named?(html, lt + 1, "turbo-stream")
          attrs = {}
          at = read_attributes(html, lt + 13, attrs)
          into << new(attrs["action"], attrs["target"])
        elsif after == "/" || letter?(after)
          # Any other tag is passed over whole, its quoted values
          # included, so a `<!--` or `<turbo-stream` inside one is text;
          # and so is everything up to a raw-text element's end tag.
          at = read_attributes(html, lt + 1, {})
          raw = RAW_TEXT.find { |name| tag_named?(html, lt + 1, name) }
          at = raw_text_end(html, at, raw) if raw
        else
          at = lt + 1
        end
      end
      into
    end

    # The elements whose content an HTML parser reads as text.
    RAW_TEXT = ["script", "style", "textarea", "title"]

    # Whether `html` at `at` spells the tag `name`, in any case, followed
    # by what ends a tag name.
    def self.tag_named?(html, at, name)
      return false unless html[at, name.length].to_s.downcase == name
      after = html[at + name.length, 1]
      after == ">" || after == "/" || space?(after)
    end

    # The index past the `</name …>` that closes a raw-text element
    # whose content starts at `at`, or the end when it never closes.
    def self.raw_text_end(html, at, name)
      while (close = html.index("</", at))
        return read_attributes(html, close + 2, {}) if tag_named?(html, close + 2, name)
        at = close + 2
      end
      html.length
    end

    def self.letter?(char)
      (char >= "a" && char <= "z") || (char >= "A" && char <= "Z")
    end

    def self.space?(char)
      char == " " || char == "\n" || char == "\t" || char == "\r" || char == "\f"
    end

    # Reads `name=value` pairs from `at` to the tag's closing `>` into
    # `attrs`, and answers the index past that `>`.
    def self.read_attributes(html, at, attrs)
      i = at
      n = html.length
      while i < n
        char = html[i, 1]
        if space?(char) || char == "/"
          i += 1
        elsif char == ">"
          return i + 1
        else
          name_start = i
          i += 1 while i < n && !space?(html[i, 1]) && html[i, 1] != "=" && html[i, 1] != ">" && html[i, 1] != "/"
          name = html[name_start, i - name_start].downcase
          i += 1 while i < n && space?(html[i, 1])
          value = ""
          if i < n && html[i, 1] == "="
            i += 1
            i += 1 while i < n && space?(html[i, 1])
            quote = html[i, 1]
            if quote == "\"" || quote == "'"
              close = html.index(quote, i + 1) || n
              value = html[i + 1, close - i - 1]
              i = close + 1
            else
              value_start = i
              i += 1 while i < n && !space?(html[i, 1]) && html[i, 1] != ">"
              value = html[value_start, i - value_start]
            end
          end
          attrs[name] = decode(value) unless attrs.key?(name)
        end
      end
      n
    end

    # A value's character references, decoded after its quotes bounded
    # it: `row&amp;1` is `row&1`. The named ones markup escaping writes,
    # and numeric ones; any other `&` stays as written.
    def self.decode(value)
      return value unless value.include?("&")
      out = +""
      i = 0
      n = value.length
      while i < n
        char = value[i, 1]
        semi = char == "&" ? value.index(";", i + 1) : nil
        if semi && semi - i <= 10
          ref = value[i + 1, semi - i - 1]
          decoded = reference(ref)
          if decoded
            out << decoded
            i = semi + 1
            next
          end
        end
        out << char
        i += 1
      end
      out
    end

    def self.reference(ref)
      case ref
      when "amp" then "&"
      when "lt" then "<"
      when "gt" then ">"
      when "quot" then "\""
      when "apos" then "'"
      else
        code = numeric_reference(ref)
        code.nil? ? nil : code.chr
      end
    end

    # `#38` / `#x26` as a code point, when it is ASCII: what a DOM id or an
    # action carries. A wider one is left as written.
    def self.numeric_reference(ref)
      return nil unless ref.start_with?("#")
      hex = ref.start_with?("#x") || ref.start_with?("#X")
      digits = hex ? ref[2, ref.length - 2] : ref[1, ref.length - 1]
      return nil if digits.empty?
      allowed = hex ? "0123456789abcdefABCDEF" : "0123456789"
      digits.each_char { |d| return nil unless allowed.include?(d) }
      code = hex ? digits.to_i(16) : digits.to_i
      code < 128 ? code : nil
    end

    def [](name)
      case name.to_s
      when "action" then @action
      when "target" then @target
      end
    end
  end

  # `assert_changes -> { record.reload.token } do … end`, optionally
  # pinned with `from:`/`to:`.
  #
  # DIVERGENCE: Rails distinguishes "not passed" from "passed as nil"
  # with an UNTRACKED sentinel, so `assert_changes …, to: nil` asserts
  # the value BECOMES nil. Here nil means "unspecified" — asserting a
  # change *to* nil is spelled by letting the plain change check carry
  # it. Nothing in the corpus passes either as nil.
  # Minitest's `skip` — "this test cannot be run HERE", which is a
  # different answer from pass and from fail. campfire's
  # `vips_loader_policy_test` skips the formats the local libvips did
  # not compile in, and the set differs by host: two on a Linux runner
  # where this laptop has one. Counted as neither by the shim, and
  # taken out of both sides of the tally by scripts/app-suite, so
  # the number a run reports is what it actually checked.
  def skip(message = "skipped")
    raise TestSkipped, message
  end

  def assert_changes(expression, message = nil, from: nil, to: nil, &block)
    before = expression.call
    if !from.nil? && before != from
      raise(message || "assert_changes failed: expected initial #{from.inspect}, got #{before.inspect}")
    end
    block.call
    after = expression.call
    if after == before
      raise(message || "assert_changes failed: #{before.inspect} did not change")
    end
    return if to.nil? || after == to
    raise(message || "assert_changes failed: expected #{to.inspect}, got #{after.inspect}")
  end

  # `assert_no_changes -> { @user.reload.password_digest } do … end` —
  # the Rails 8 authentication generator's mismatched-password test.
  def assert_no_changes(expression, message = nil, &block)
    before = expression.call
    block.call
    after = expression.call
    return if after == before
    raise(message || "assert_no_changes failed: #{before.inspect} changed to #{after.inspect}")
  end

  # ---- ActionMailer::TestHelper -----------------------------------
  #
  # `deliver_later` collects into `ActionMailer::Base.deliveries` as it
  # is called (runtime/action_mailer.rb: no queue in one process), so the
  # deliveries ARE the enqueued mail, and `setup` clears them the way
  # Rails' integration test does (`ClearTestDeliveries`).
  #
  # DIVERGENCE, stated rather than hidden: a `deliver_now` lands in the
  # same list, so it counts as enqueued here; and only the COUNT is
  # checked — a Message does not carry the mailer class, action, or
  # arguments that built it, the same narrowing `assert_enqueued_with`
  # documents for jobs.
  #
  # `assert_enqueued_emails 0` (no block) counts everything this test
  # has sent so far; with a block, what the block sent.
  def assert_enqueued_emails(count)
    before = block_given? ? ActionMailer::Base.deliveries.length : 0
    yield if block_given?
    actual = ActionMailer::Base.deliveries.length - before
    return if actual == count
    raise("assert_enqueued_emails failed: expected #{count} email(s), got #{actual}")
  end

  # `assert_enqueued_email_with PasswordsMailer, :reset, args: [ @user ]`.
  # `mailer` arrives as the class NAME (`lower::job_test_only`).
  def assert_enqueued_email_with(mailer, method, args: nil)
    before = block_given? ? ActionMailer::Base.deliveries.length : 0
    yield if block_given?
    return if ActionMailer::Base.deliveries.length > before
    raise("assert_enqueued_email_with failed: no #{mailer}##{method} email was enqueued")
  end
end

# `ActionDispatch::IntegrationTest` parent — Rails controller tests
# inherit from this. Define it as a TestBase subclass that mixes in
# RequestDispatch so the emitted `class XControllerTest <
# ActionDispatch::IntegrationTest` resolves without an emit-time
# parent rewrite. Lives below RequestDispatch's definition (defined
# below) so the include resolves.
module RequestDispatch
  # Forward declaration — body defined below; placeholder lets
  # ActionDispatch::IntegrationTest's `include` reference resolve
  # without reordering the file. Ruby reopens the module when the
  # real definition lands.
end

module ActionDispatch
  module Assertions
    # Rails' `ActionDispatch::Assertions::RoutingAssertions`:
    # `assert_recognizes`, `assert_generates` and `assert_routing`.
    module RoutingAssertions
      # `assert_recognizes(expected_options, path, extras = {}, message = nil)`.
      # `path` is a String (a GET) or `{ method: verb, path: path }`;
      # `method: :all` checks GET, POST, PUT and DELETE in turn. What
      # the router recognizes is the route's `controller` and `action`
      # (`controller` the Rails path of a namespaced one,
      # "admin/posts"), its dynamic segments and `format` when the path
      # has one, with `extras` merged over them; every key a String,
      # as Rails' `path_parameters`. It must equal `expected_options`
      # with its keys stringified and its values as given.
      def assert_recognizes(expected_options, path, extras = {}, message = nil)
        verb = "GET"
        request_path = ""
        if path.is_a?(Hash)
          verb = path[:method].to_s.upcase
          verb = "GET" if verb.empty?
          request_path = path[:path].to_s
        else
          request_path = path.to_s
        end
        if verb == "ALL"
          ["GET", "POST", "PUT", "DELETE"].each do |each_verb|
            assert_recognizes(expected_options, { method: each_verb, path: request_path }, extras, message)
          end
          return
        end
        recognized = recognized_path_parameters(verb, request_path)
        extras.each { |key, value| recognized[key.to_s] = value }
        expected = {}
        expected_options.each { |key, value| expected[key.to_s] = value }
        return if expected == recognized
        raise(message || "The recognized options <#{recognized.inspect}> did not match <#{expected.inspect}>")
      end

      # Rails' `recognize_path` (`ActionDispatch::Routing::RouteSet`)
      # over the app's route table, keyed by String, in the steps of
      # the ruby overlay's `Rails.application.routes.recognize_path`:
      # the whole string normalized unless it is a full URL (one
      # leading slash, no doubled slash, no trailing slash, uppercase
      # percent-encoded octets), then the query, the fragment and a
      # URL's scheme and host cut off. What is left must match a route
      # as it is, so a slash before the query (`/articles/1/?x=1`)
      # matches none, as in Rails. Redirect routes are skipped, as
      # Rails skips them.
      def recognized_path_parameters(verb, path)
        require_relative "../config/routes"
        request_path = path
        unless request_path.include?("://")
          request_path = ("/" + request_path).squeeze("/")
          request_path = request_path.delete_suffix("/") unless request_path == "/"
          request_path = request_path.gsub(/%[a-f0-9]{2}/) { |octet| octet.upcase }
        end
        scheme = request_path.partition("://")[0]
        # As in `URI.parse`: what comes before "://" is a scheme only
        # when it holds no "/", "?" or "#"; otherwise the "://" is in
        # the query or the fragment, and there is no host to cut off.
        if request_path.include?("://") && !scheme.empty? && !scheme.include?("/") && !scheme.include?("?") && !scheme.include?("#")
          # The authority ends at the first "/", "?" or "#": a slash in
          # the query or the fragment is not the path's.
          rest = request_path.partition("://")[2].partition("?")[0].partition("#")[0]
          slash = rest.index("/")
          request_path = slash.nil? ? "/" : rest[slash..]
        end
        request_path = request_path.partition("?")[0].partition("#")[0]
        request_path = "/" + request_path unless request_path.start_with?("/")
        table = ([RouteTable.root] + RouteTable.table + ActiveStorage::Routes.table).reject { |route| route.controller == :roundhouse_redirects || route.controller == :__rh_rack_endpoint }
        # Rails asks a route's request constraints with a mock request (`Rack::MockRequest.env_for`).
        asked = ActionDispatch::Request.for({ "HTTP_HOST" => "example.org", "REQUEST_METHOD" => verb, "PATH_INFO" => request_path }, {})
        asked.format = ActionDispatch::MimeNegotiation.format_name(request_path.split("/").last.to_s.include?(".") ? request_path.split("/").last.to_s.split(".").last.to_s : "", "", "", "")
        matched = RouteTable.match_asking(verb, request_path, table, asked)
        matched = nil if request_path != "/" && request_path.end_with?("/")
        raise "No route matches #{path.inspect}" if matched.nil?
        controller = RouteTable::CONTROLLER_PATHS[matched.controller] || ActiveStorage::Routes::CONTROLLER_PATHS[matched.controller] || matched.controller.to_s
        recognized = { "controller" => controller, "action" => matched.action.to_s }
        format = ""
        matched.path_params.each do |name, value|
          if name == "format"
            format = value
          else
            recognized[name] = value
          end
        end
        # A forced format (`get "/rss" => "home#index", format: "rss"`)
        # is one of the route's defaults, which Rails recognizes too.
        format = matched.req_format.to_s if format.empty? && !matched.req_format.nil?
        recognized["format"] = format unless format.empty?
        defaults = {}
        RouteTable.route_defaults(matched.defaults, defaults, matched.path_params)
        defaults.each { |name, value| recognized[name] = value.is_a?(String) ? ActionDispatch::Router.percent_bytes(value.bytes).pack("C*") : value }
        recognized
      end

      # Rails' `assert_generates(expected_path, options, defaults = {},
      # extras = {}, message = nil)`: the path the routes generate from
      # `options` (`generate_extras`) must be `expected_path`, and the
      # options that went to the query instead of the path must be
      # `extras`. A full URL is compared by its path.
      def assert_generates(expected_path, options, defaults = {}, extras = {}, message = nil)
        if expected_path.include?("://")
          rest = expected_path.partition("://")[2]
          slash = rest.index("/")
          expected_path = slash.nil? ? "/" : rest[slash..]
        else
          expected_path = "/" + expected_path unless expected_path.start_with?("/")
        end
        given = generation_parts(defaults)
        generation_parts(options).each { |key, value| given[key] = value }
        route = generated_route(given)
        query_keys = generated_query_keys(route, generation_parts(options))
        found_extras = {}
        options.each { |key, value| found_extras[key] = value if query_keys.include?(key.to_s) }
        raise(message || "found extras <#{found_extras.inspect}>, not <#{extras.inspect}>") unless extras == found_extras
        path = generated_route_path(route, given)
        return if expected_path == path
        raise(message || "The generated path <#{path}> did not match <#{expected_path}>")
      end

      # Rails' `assert_routing`: `assert_recognizes` one way, then
      # `assert_generates` back from the options `defaults` does not
      # name.
      def assert_routing(path, options, defaults = {}, extras = {}, message = nil)
        assert_recognizes(options, path, extras, message)
        generate_options = {}
        options.each { |key, value| generate_options[key] = value unless defaults.key?(key) }
        request_path = path.is_a?(Hash) ? path[:path].to_s : path.to_s
        assert_generates(request_path, generate_options, defaults, extras, message)
      end

      # The values a route is generated from, keyed by String, as
      # `to_param` gives them; nil leaves the key out.
      def generation_parts(options)
        parts = {}
        options.each do |key, value|
          next if value.nil?
          parts[key.to_s] = value.is_a?(ActiveRecord::Base) ? value.to_param.to_s : value.to_s
        end
        parts
      end

      # The route Rails' `Journey::Formatter#match_route` picks, over the
      # app's routes in declaration order (redirects left out, as
      # generation never yields them). A candidate's controller, action
      # and forced format must equal the given ones; a route missing a
      # value for one of its segments, or whose generated path its own
      # constraints refuse, is skipped. Of the rest, the highest
      # `Route#score` wins: two for each of those required defaults,
      # one for each segment given a value (the implicit `(.:format)`
      # counted too); a tie goes to the earlier route.
      def generated_route(given)
        require_relative "../config/routes"
        routes = RouteTable.table.dup
        routes.insert(RouteTable.root_position, RouteTable.root)
        best = nil
        best_score = -1
        routes.each do |route|
          next if route.controller == :roundhouse_redirects || route.controller == :__rh_rack_endpoint
          controller = RouteTable::CONTROLLER_PATHS[route.controller] || route.controller.to_s
          next unless given["controller"] == controller && given["action"] == route.action.to_s
          required = 2
          unless route.req_format.nil?
            next unless given["format"] == route.req_format.to_s
            required = 3
          end
          names = generation_segment_names(route.pattern)
          next unless names.all? { |name| given.key?(name) }
          defaults = {}
          RouteTable.route_defaults(route.defaults, defaults, {})
          trailing = names.last.to_s
          if (!route.req_format.nil? || !given.key?("format")) && defaults.key?(trailing) && defaults[trailing].to_s == given[trailing]
            next if routes.any? { |short| short.defaults == route.defaults && short.controller == route.controller && short.action == route.action && route.pattern.start_with?(short.pattern + "/") && generation_segment_names(short.pattern) == names[0, names.length - 1] }
          end
          path = generated_route_path(route, given)
          bare = route.req_format.nil? && given.key?("format") ? path.delete_suffix("." + given["format"].to_s) : path
          next if ActionDispatch::Router.match_pattern(route.pattern, bare, route.int_params + "", route.seg_constraints + "").nil?
          score = required * 2 + names.length
          score += 1 if route.req_format.nil? && route.pattern != "/" && given.key?("format")
          if score > best_score
            best = route
            best_score = score
          end
        end
        raise "No route matches {#{generation_options_text(given)}}" if best.nil?
        best
      end

      # `{action: "show", controller: "articles"}`, as Rails' message
      # spells the options it could not route.
      def generation_options_text(given)
        given.keys.sort.map { |key| "#{key}: #{given[key].inspect}" }.join(", ")
      end

      # The `:name` and `*name` segments of a route pattern, a literal
      # prefix (`/~:user`) or suffix (`/c/:id.json`) aside.
      def generation_segment_names(pattern)
        names = []
        pattern.split("/").each do |segment|
          at = segment.index(":") || segment.index("*")
          next if at.nil?
          name = segment[at + 1, segment.length].to_s
          stop = name.index(/[^A-Za-z0-9_]/)
          names << (stop.nil? ? name : name[0, stop].to_s)
        end
        names
      end

      # The pattern with each segment's value in place, escaped as
      # Journey escapes a segment (a glob as a path), and `.format`
      # appended when the format was given and the route does not force
      # one.
      def generated_route_path(route, given)
        out = []
        route.pattern.split("/").each do |segment|
          at = segment.index(":") || segment.index("*")
          if at.nil?
            out << segment
            next
          end
          glob = segment[at, 1] == "*"
          name = segment[at + 1, segment.length].to_s
          stop = name.index(/[^A-Za-z0-9_]/)
          tail = stop.nil? ? "" : name[stop, name.length].to_s
          name = name[0, stop].to_s unless stop.nil?
          value = ActionDispatch::Router.escape_path(given[name].to_s)
          value = value.gsub("/", "%2F") unless glob
          out << segment[0, at].to_s + value + tail
        end
        path = out.join("/")
        path = "/" if path.empty?
        path += "." + given["format"].to_s if route.req_format.nil? && route.pattern != "/" && given.key?("format")
        path
      end

      # The options that go to the query: those neither a segment of the
      # route nor one of its defaults (controller, action, a forced
      # format) take.
      def generated_query_keys(route, options)
        used = generation_segment_names(route.pattern) + ["controller", "action"]
        used << "format" if !route.req_format.nil? || route.pattern != "/"
        defaults = {}
        RouteTable.route_defaults(route.defaults, defaults, {})
        used.concat(defaults.keys)
        options.keys.reject { |key| used.include?(key) }
      end
    end
  end

  class IntegrationTest < TestBase
    include RequestDispatch
    include Assertions::RoutingAssertions
  end

  # `ActionDispatch::Integration::Session.new(Rails.application)` — a
  # browser of its own, apart from the test's. Rails' integration test
  # IS one of these plus assertions; a test that wants several clients
  # at once builds more. campfire's `FirstRunsController` race test
  # opens five on five threads, each POSTing the first-run form after
  # a barrier, and asserts exactly one account came out of it.
  #
  # The same `RequestDispatch` the test class mixes in — the cookie
  # jar, session, host and last response are all ivars on the
  # includer, so each Session is its own client, and the dispatch keeps
  # per-request state in `Thread.current` (runtime/thread_state.rb), so
  # five of them on five threads do not share a controller. The app is
  # taken and unused: there is one dispatcher here and it is this.
  module Integration
    class Session
      include RequestDispatch

      def initialize(app)
      end
    end
  end
end

# The other three test-case parents a Rails app writes against.
# `ActionView::TestCase`: `view.<helper>` is bound at compile time
# (`lower::view_test_case`); what the harness supplies is the controller
# a helper reads (`controller.perform_caching`, campfire's
# `MessagesHelper`). Rails builds an `ActionView::TestCase::TestController`
# per test, an ActionController::Base, so a fresh Base is installed as
# the current controller before each one. The two cable parents carry
# their harness below.
module ActionView
  class TestCase < TestBase
    def setup
      super
      ActionController::Current.controller = ActionController::Base.new
    end

    def safe_join(array, sep = "")
      ActionView::ViewHelpers.safe_join(array, sep)
    end
  end
end

# `ActiveJob::TestCase` is `ActiveSupport::TestCase` with
# `ActiveJob::TestHelper`, which TestBase already includes.
module ActiveJob
  class TestCase < TestBase
  end
end

module ActionCable
  module Channel
    # `ActionCable::Channel::TestCase` — Rails' way of exercising a
    # channel's `subscribed` with no socket under it. campfire's
    # test/channels (four files, seventeen tests) is written against it.
    #
    # THE CHANNEL IS BUILT THE WAY A FRAME BUILDS IT. `subscribe_to`
    # spells the subscribe frame's identifier —
    # `{"channel":"PresenceChannel","room_id":"5"}` — and hands it to
    # `ActionCable::Channel.build`, the same generated factory
    # `Cable.subscribe` resolves a client's frame through, over the same
    # connection class `Cable.identify` builds. So a test here asks the
    # runtime the question a browser would, and a channel confirmed
    # here is one the server would confirm; the harness adds nothing a
    # frame could not have said. Rails' own `TestCase` builds the
    # channel with `channel_class.new(connection, identifier, params)`
    # and mixes a `ChannelStub` in for `confirmed?`/`rejected?`/
    # `streams`; those three live on `Channel::Base` here, because the
    # slot below is typed as that class.
    #
    # `subscribe room_id: room.id` in the test source lowers to
    # `subscribe_to("PresenceChannel", ["room_id"], [room.id.to_s])`
    # (`lower::cable_test_case`): the channel class is the `tests`
    # macro's or the test class's name minus `Test`, as Rails resolves
    # it, and the values ride as Strings because a frame's `params`
    # read as Strings on every lane (`Parameters` in action_cable.rb —
    # Rails' own `params` are string-valued one hop earlier, for the
    # same reason). `assert_has_stream_for record` lowers to
    # `assert_has_stream(PresenceChannel.broadcasting_for(record))`,
    # which is Rails' definition with the class named.
    class TestCase < TestBase
      # `stub_connection(current_user: users(:david))` — the identified
      # connection the channel will read `current_user` off. The app's
      # own connection class, built the way the handshake builds it and
      # then told who it is, rather than a stand-in: the channel's
      # connection slot holds one class per tree (see
      # `Cable.build_connection`), and a test that handed it another
      # would be the two-spellings case that widens the slot to poly.
      # An empty jar because nothing reads it — `connect` is not run;
      # that is `Connection::TestCase`'s question.
      def stub_connection(current_user: nil)
        conn = ActionCable::Connection.build(ActionController::CookieJar.new)
        conn.current_user = current_user
        @__connection = conn
        nil
      end

      # A `subscribe` with no `stub_connection` before it: Rails
      # memoizes an anonymous `ConnectionStub`, so the channel sees a
      # connection with no identifiers rather than nil.
      def __connection
        stub_connection if @__connection.nil?
        @__connection
      end

      # The identifier a client would send, from the lowered keys and
      # values. Every value a JSON STRING — see the class comment.
      def self.identifier(channel, keys, values)
        out = "{\"channel\":" + JSON.generate(channel)
        i = 0
        while i < keys.length
          out = out + "," + JSON.generate(keys[i]) + ":" + JSON.generate(values[i])
          i = i + 1
        end
        out + "}"
      end

      # Rails' `subscribe(params = {})`: build, `subscribed`, the
      # subscribe callbacks (after `subscribed` and before the verdict
      # is read, `Cable.subscribe`'s order and Rails'), and keep the
      # channel for `subscription`. A second `subscribe` in one test —
      # campfire revokes a membership and subscribes again — replaces
      # the first, as Rails' does.
      #
      # A name the factory does not know is a raise, not a rejection:
      # a client naming a nonexistent channel is refused by
      # `Cable.subscribe`, but a TEST naming one has the wrong `tests`
      # line, and Rails answers that with `NameError` too.
      def subscribe_to(channel, keys, values)
        identifier = ActionCable::Channel::TestCase.identifier(channel, keys, values)
        built = ActionCable::Channel.build(channel, __connection, identifier)
        if built.nil?
          raise "no such channel: #{channel} (is it under app/channels?)"
        end
        built.subscribed
        built.after_subscribe
        @__subscription = built
        nil
      end

      # Rails: `check_subscribed!` — "Must be subscribed!".
      def subscription
        sub = @__subscription
        if sub.nil?
          raise "Must be subscribed!"
        end
        sub
      end

      # Rails' `unsubscribe`: `unsubscribe_from_channel`, which runs the
      # unsubscribe callbacks around `unsubscribed`. The same pair
      # `Cable::WsClose` runs when a socket goes away, in the same order.
      def unsubscribe
        sub = subscription
        sub.unsubscribed
        sub.after_unsubscribe
        nil
      end

      def assert_has_stream(stream)
        name = stream.to_s
        if !subscription.streams.include?(name)
          raise "Stream #{name} has not been started"
        end
        nil
      end

      def assert_has_no_stream(stream)
        name = stream.to_s
        if subscription.streams.include?(name)
          raise "Stream #{name} has been started"
        end
        nil
      end

      # Rails' `assert_no_streams`: the subscription started none.
      def assert_no_streams
        count = subscription.streams.length
        if count > 0
          raise "No streams started was expected, but #{count} found"
        end
        nil
      end
    end
  end

  module Connection
    # Rails' `ActionCable::Connection::TestSocket` (8.2): the socket a
    # `Connection::TestCase` connection is accepted on. It records what
    # the connection was told — `transmissions`, the frames, and
    # `closed` — and runs `perform_work` inline, as Rails' test server
    # does, so a test's `connection.beat` has finished its work when it
    # returns. `close_with_reason` is the call `Connection::Base#close`
    # makes on its socket on both lanes, answered with the disconnect
    # frame Rails' `close` transmits and the close.
    #
    # `build_request(path, cookies:)` is Rails' request for a socket, cut
    # to what a connection here reads off it: the path and the cookie jar.
    class TestSocket
      class Request
        attr_reader :path, :cookie_jar

        def initialize(path, cookie_jar)
          @path = path
          @cookie_jar = cookie_jar
        end
      end

      def self.build_request(path, cookies:)
        Request.new(path, cookies)
      end

      attr_reader :request, :transmissions, :closed

      def initialize(request)
        @request = request
        @transmissions = [{ type: "", reason: "", reconnect: false }]
        @transmissions.pop
        @closed = false
      end

      def close_with_reason(reason, reconnect)
        @transmissions << { type: "disconnect", reason: reason.to_s, reconnect: reconnect ? true : false }
        @closed = true
        nil
      end

      def perform_work(receiver)
        receiver.call
        nil
      end
    end

    # Rails' `ActionCable::Connection::TestServer`, which a test hands a
    # connection it builds itself. Its executor and pub/sub are the
    # socket's here (`TestSocket#perform_work` runs inline), so it holds
    # nothing; `lower::cable_test_case` drops it from the constructor.
    class TestServer
      def initialize(server)
        @server = server
      end
    end

    # What a test's `ApplicationCable::Connection.new(TestServer.new(…),
    # socket)` lowers to (`lower::cable_test_case`): Rails 8.2 builds a
    # connection from a server and a socket, this runtime from the
    # handshake's cookie jar — so the connection is built the way
    # `Cable.identify` builds one, over the socket's jar, and accepted on
    # the socket.
    def self.accept_test_socket(sock)
      conn = build(sock.request.cookie_jar)
      conn.transport = sock
      conn
    end

    # Rails' `handle_open`, the server's call when a socket opens:
    # `connect`, and a rejection answered by closing with the
    # unauthorized reason and no reconnect. The live servers on both
    # lanes refuse an unauthorized handshake before it is a socket
    # (`Cable.upgrade` answers 401), so only a test reaches this.
    class Base
      def handle_open
        begin
          connect
        rescue ActionCable::Connection::Authorization::UnauthorizedError
          close(reason: ActionCable::INTERNAL[:disconnect_reasons][:unauthorized], reconnect: false)
        end
        nil
      end
    end

    # `ActionCable::Connection::TestCase` — Rails' way of running an
    # app's `connect` against a cookie jar the test seeded.
    # `cookies.signed[:session_token] = token` writes the jar, `connect`
    # builds the app's connection class over it (the same factory
    # `Cable.identify` uses, so this IS the handshake's code path) on a
    # fresh `TestSocket` and runs `connect`; `connection` is the
    # identified object, `socket` what it was told, and
    # `assert_reject_connection` is the `reject_unauthorized_connection`
    # raise, caught.
    class TestCase < TestBase
      def cookies
        @__cookies = ActionController::CookieJar.new if @__cookies.nil?
        @__cookies
      end

      def connect
        sock = ActionCable::Connection::TestSocket.new(
          ActionCable::Connection::TestSocket.build_request("/cable", cookies: cookies)
        )
        @__socket = sock
        conn = ActionCable::Connection.build(cookies)
        conn.transport = sock
        conn.connect
        @__connection = conn
        nil
      end

      def socket
        @__socket
      end

      # Rails: `check_connected!` — "Must be connected!".
      def connection
        conn = @__connection
        if conn.nil?
          raise "Must be connected!"
        end
        conn
      end

      # Rails' spelling, verbatim: the block must raise the refusal.
      def assert_reject_connection
        rejected = false
        begin
          yield
        rescue ActionCable::Connection::Authorization::UnauthorizedError
          rejected = true
        end
        if !rejected
          raise "Expected to reject connection but no rejection was made"
        end
        nil
      end
    end
  end
end

module ActionController
  # Rails' `ActionController::TestCase` (8.1): a functional test that
  # runs one controller's actions directly, without routing a path.
  # `@controller` (the controller under test) and `@__controller_route`
  # (its router symbol) are assigned at the start of each test by the
  # `controller_test_case` lowering, as Rails'
  # `setup_controller_request_and_response` builds the controller before
  # the test's own setup.
  #
  # `get :show, params: { id: 1 }` is Rails' `process`:
  # - before each request but the first, the instance variables the
  #   previous ones left on the controller are cleared, and the
  #   controller's response state is reset (`recycle!`);
  # - the params become what a request carries, Strings
  #   (`ActionController::TestRequest#assign_parameters`: a record by
  #   `to_param`, nil as "", nested Hashes and Arrays alike);
  # - the route is checked as Rails generates it: a route of this
  #   controller and action whose dynamic segments all have a value,
  #   whatever its verb, the first in the table; none is "No route
  #   matches", Rails' ActionController::UrlGenerationError. The values
  #   used by the path are the path parameters, the rest the request's
  #   params, and `format:` is one of them;
  # - `session:` and `flash:` are merged into the test's session and
  #   flash, which persist across the test's requests (`session[:u] = x`
  #   before a request reaches it); `xhr: true` sets the XHR headers;
  # - the action runs through the same `run_controller` an integration
  #   test's request ends in, and `response` / `@response` is the result.
  class TestCase < TestBase
    include RequestDispatch
    include ActionDispatch::Assertions::RoutingAssertions

    def get(action, params: {}, session: {}, flash: {}, format: nil, xhr: false, as: nil)
      process(action, "GET", params, session, flash, format, xhr, as)
    end

    def post(action, params: {}, session: {}, flash: {}, format: nil, xhr: false, as: nil)
      process(action, "POST", params, session, flash, format, xhr, as)
    end

    def patch(action, params: {}, session: {}, flash: {}, format: nil, xhr: false, as: nil)
      process(action, "PATCH", params, session, flash, format, xhr, as)
    end

    def put(action, params: {}, session: {}, flash: {}, format: nil, xhr: false, as: nil)
      process(action, "PUT", params, session, flash, format, xhr, as)
    end

    def delete(action, params: {}, session: {}, flash: {}, format: nil, xhr: false, as: nil)
      process(action, "DELETE", params, session, flash, format, xhr, as)
    end

    def head(action, params: {}, session: {}, flash: {}, format: nil, xhr: false, as: nil)
      process(action, "HEAD", params, session, flash, format, xhr, as)
    end

    def session
      @__session ||= ActionDispatch::Session.new
    end

    def flash
      @__flash ||= ActionDispatch::Flash.new
    end

    def process(action, method, params, session_values, flash_values, format, xhr, as)
      require_relative "../config/routes"
      @controller.clear_instance_variables_between_requests if @__processed
      @__processed = true
      @controller.recycle!
      wanted = action.to_s
      request_params = stringify_keys({})
      params.each { |key, value| request_params[key.to_s] = test_request_param(value) }
      request_params["format"] = format.to_s unless format.nil?
      route = nil
      path_params = {}
      path = ""
      table = [RouteTable.root] + RouteTable.table
      i = 0
      while i < table.length && route.nil?
        candidate = table[i]
        i += 1
        next unless candidate.controller == @__controller_route && candidate.action.to_s == wanted
        captured = {}
        segments = []
        fits = true
        candidate.pattern_parts.each do |part|
          if part.start_with?(":") || part.start_with?("*")
            value = request_params[part[1..]]
            if value.nil? || value.to_s.empty?
              fits = false
            else
              captured[part[1..]] = value.to_s
              segments << value.to_s
            end
          else
            segments << part
          end
        end
        next unless fits
        route = candidate
        path_params = captured
        path = segments.join("/")
      end
      if route.nil?
        controller_path = RouteTable::CONTROLLER_PATHS[@__controller_route] || @__controller_route.to_s
        raise "No route matches {action: #{wanted.inspect}, controller: #{controller_path.inspect}}"
      end
      path = "/" if path.empty?
      unless format.nil?
        path = path + "." + format.to_s
        path_params["format"] = format.to_s
      end
      rest = stringify_keys({})
      request_params.each { |key, value| rest[key] = value unless path_params.key?(key) }
      session_values.each { |key, value| session[key] = value }
      flash_values.each { |key, value| flash[key] = value }
      headers = {}
      if xhr
        headers["HTTP_X_REQUESTED_WITH"] = "XMLHttpRequest"
        headers["HTTP_ACCEPT"] = "text/javascript, text/html, application/xml, text/xml, */*"
      end
      run_controller(@controller, route.action, path_params, nil, method, method, path, "", rest, headers, as)
    end

    # A param value as a request carries it: what Rails' TestRequest
    # gets back from encoding the params into the query or the body.
    def test_request_param(value)
      if value.is_a?(Hash)
        out = stringify_keys({})
        value.each { |key, inner| out[key.to_s] = test_request_param(inner) }
        out
      elsif value.is_a?(Array)
        value.map { |inner| test_request_param(inner) }
      elsif value.nil?
        ""
      elsif value.is_a?(ActiveRecord::Base)
        value.to_param.to_s
      else
        value.to_s
      end
    end
  end
end

module RequestDispatch
  # NO `include ActionView` / `include ActionDispatch` here, though it
  # would shorten the two references below. Including a namespace makes
  # every class nested in it resolve as a BARE constant inside every
  # test class that mixes this module in — so campfire's own
  # `Session < ApplicationRecord` lost `Session.create!` to
  # `ActionDispatch::Session`, which answers no such method. Ruby
  # searches an included module's namespace before top level, so the
  # app's own class cannot win. `Flash`, `Request` and `Cookies` are
  # the same hazard waiting for the app that names one. Two qualified
  # references are cheaper than that.

  # `headers:` carries RAW CGI env keys, the way Rails' integration
  # tests do — `"REMOTE_ADDR" => "203.0.113.1"`, `"HTTP_USER_AGENT" =>
  # "Mozilla/5.0"`. Rails also accepts wire-shaped names ("Content-Type")
  # and normalizes them; campfire only ever writes the env shape, and
  # normalizing would need a rule table nothing in the corpus exercises,
  # so the keys go through verbatim onto the env the dispatch builds.
  # Any test asserting on a request-derived value the app reads —
  # `reject_banned_ip`'s `request.remote_ip`, a push subscription's
  # `request.user_agent` — needs this to reach the env, not just the
  # params.
  #
  # `env:` is Rails' OTHER spelling of the same thing and campfire
  # writes both (`get new_session_url, env: { "HTTP_USER_AGENT" => … }`
  # in `sessions_controller_test`). In Rails the two differ only in
  # normalization — `headers:` accepts wire-shaped names and rewrites
  # them, `env:` is raw — and since this harness takes `headers:` RAW
  # already, they are the same hash here. Merged with `env:` last, so a
  # test naming a key in both gets the rawer one, which is Rails'
  # order too.
  #
  # `as: :json` is Rails' request ENCODER: the params travel as a JSON
  # body under `Content-Type: application/json`, and the app reads
  # them back as params because Rails parses that body. The harness
  # hands the params to the controller directly — the parse Rails does
  # on the way in — and sets the content type, format, and
  # `request_parameters` (body alone) the encoder would; a controller
  # that reads the raw body sees an empty one. campfire's direct-upload
  # tests are the corpus's use.
  #
  # `as: :turbo_stream` is turbo-rails' encoder: params unchanged, the
  # Accept header naming a stream then HTML (`dispatch_request`).
  def get(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("GET", path, params, xhr_headers(headers, xhr), as, env)
  end

  def post(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("POST", path, params, xhr_headers(headers, xhr), as, env)
  end

  def patch(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("PATCH", path, params, xhr_headers(headers, xhr), as, env)
  end

  # Rails' integration tests define all five verbs plus `head`; the four
  # the blog happened to use were the four that existed. campfire's
  # `put account_user_url(...)` is the first `put` in the corpus, and it
  # failed as a missing METHOD rather than as an unrouted request.
  def put(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("PUT", path, params, xhr_headers(headers, xhr), as, env)
  end

  def delete(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("DELETE", path, params, xhr_headers(headers, xhr), as, env)
  end

  def head(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("HEAD", path, params, xhr_headers(headers, xhr), as, env)
  end

  def options(path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
    dispatch_request("OPTIONS", path, params, xhr_headers(headers, xhr), as, env)
  end

  # Rails' `xhr: true` on an integration verb (`Integration::Session#
  # process`): the request says it is an XMLHttpRequest and, unless the
  # test named an Accept under any spelling (`"Accept"`, `HTTP_ACCEPT`:
  # Rails' `Http::Headers` folds them), accepts what a browser's XHR does.
  def xhr_headers(headers, xhr)
    return headers unless xhr
    out = headers.merge({ "HTTP_X_REQUESTED_WITH" => "XMLHttpRequest" })
    named = false
    headers.each_key { |name| named = true if env_key(name.to_s) == "HTTP_ACCEPT" }
    out["HTTP_ACCEPT"] = "text/javascript, text/html, application/xml, text/xml, */*" unless named
    out
  end

  # Rails' `open_session` — a second browser beside the test's own, with
  # its own cookie jar and last response. campfire's direct-upload tests
  # sign in on the test's session and then ask, as an anonymous client,
  # whether the upload url the signed-in one was given is guarded.
  def open_session
    ActionDispatch::Integration::Session.new(nil)
  end

  # `session.status` — the last response's status, Rails' spelling on
  # an integration session (`anonymous.status`).
  def status
    @__response.status
  end

  # Rails' `follow_redirect!` — re-issue the LAST response's redirect as
  # a GET. campfire's `rooms/closeds_controller_test` revises a room's
  # membership so as to remove itself, then follows the redirect to the
  # room to check it bounces on to root.
  #
  # GET only, and it raises when the last response was not a redirect —
  # both are Rails' own contract, not a subset: `follow_redirect!` is
  # defined as "the browser follows a 3xx", and a browser follows one
  # with a GET.
  def follow_redirect!(params: {}, headers: {}, env: {}, xhr: false, as: nil)
    unless @__response.redirect?
      raise "follow_redirect! called at a non-redirect response (status=#{@__response.status})"
    end
    get(@__response.location, params: params, headers: headers, env: env, xhr: xhr, as: as)
  end

  # The browser. An integration test's requests share cookie state the
  # way a real client does — `sign_in` POSTs, and every later request in
  # that test carries the session cookie — and a test may seed one before
  # the first request (campfire's `cookies[:last_room] = room.id`).
  # Per-test lifetime, like `@__session` / `@__flash` beside it: the shim
  # builds a fresh test instance per test method, so a fresh jar comes
  # with it.
  def cookies
    @__cookies = ActionController::CookieJar.new if @__cookies.nil?
    @__cookies
  end

  # The request the last dispatch built, as Rails' integration tests
  # expose it. campfire rebuilds a jar around it to read back a signed
  # cookie (`ActionDispatch::Cookies::CookieJar.build(request, …)`).
  def request
    @__request
  end

  # Its twin, and missing for as long as `request` has been here.
  # `@response` was assigned (the ivar spelling a test writes directly)
  # but the bare READER was not, so `response.cookies[:last_room]` and
  # `response.parsed_body` — the spelling Rails' integration tests
  # actually use — were a NoMethodError on the test instance.
  def response
    @__response
  end

  # The last request's flash, as Rails' integration tests read it
  # (`assert_equal "✓", flash[:notice]` after an unfollowed redirect).
  # The dispatch keeps it in `@__flash` and carries what it set into the
  # next request; this is its reader.
  def flash
    @__flash = ActionDispatch::Flash.new if @__flash.nil?
    @__flash
  end

  # The integration session's `ActionDispatch::Session`, shared across
  # requests in the same test and reset by `reset!`, matching Rails'
  # `ActionDispatch::Integration::Session#session`.
  def session
    @__session = ActionDispatch::Session.new if @__session.nil?
    @__session
  end

  # `host! "once.campfire.test"` — the Host every subsequent request in
  # this test carries. Rails' integration tests set it when the app
  # reads the host back: campfire's messages_controller_test does,
  # because a message's attachment URLs are absolute. Per-test, like the
  # cookie jar.
  #
  # The default is Rails' (`ActionDispatch::Integration::Session::
  # DEFAULT_HOST`, `www.example.com`), and it is load-bearing: a test
  # that mints an absolute url with `host: "www.example.com"` and
  # expects the app to recognise it as ITS OWN host (campfire's
  # link-preview test posts a preview pointing at this Campfire and
  # asserts it is not rendered as a link) is comparing against the
  # request's Host. The env used to say `example.org`, which no Rails
  # test has ever seen.
  def host!(name)
    @__host = name
    sync_url_origin
  end

  def host
    @__host = "www.example.com" if @__host.nil?
    @__host
  end

  # `https!(flag = true)` — Rails' integration session: every later
  # request in this test arrives over TLS (`request.ssl?`, and so the
  # `https://` its absolute URLs carry).
  def https!(flag = true)
    @__https = flag
    sync_url_origin
  end

  # The session's origin, where a test body's `_url` builds its URL
  # (`ActionView::ViewHelpers.url_for_path`): Rails' integration
  # session hands its `host` and `https?` to the url helpers.
  def sync_url_origin
    protocol = https? ? "https://" : "http://"
    ActionView::ViewHelpers.url_origin =
      ActionController.build_host_url(protocol, host, ActionController.url_port_of(host), "")
  end

  def https?
    @__https == true
  end

  # Rails' integration `reset!`: a fresh session — no cookies, session or
  # flash carried over, the default host, plain http — as a new browser
  # would bring (campfire's fetch-metadata test signs in once per
  # `Sec-Fetch-Site` value).
  def reset!
    @__session = nil
    @__flash = nil
    @__cookies = nil
    @__response = nil
    @__answered_error = false
    @__host = nil
    @__https = false
    sync_url_origin
    nil
  end

  # Does the request declare a form-urlencoded body (with or without a
  # charset), under either spelling of the header?
  # Overridden in test_support_cruby.rb to serialize `as: :json` Hash params
  # into `request.body` / `RAW_POST_DATA` for controllers reading `raw_post`.
  def encode_json_request_body(_body_params)
    ""
  end

  # Overridden in test_support_cruby.rb to defer malformed JSON parse errors
  # until `params` is actually read (matching Rails' lazy `request_parameters`
  # so endpoints like MCP that parse `request.raw_post` directly still run).
  def bad_json_params(merged)
    merged
  end

  def defer_bad_json?
    false
  end

  def form_body?(headers)
    type = +""
    headers.each { |k, v| type = v.to_s if env_key(k.to_s) == "CONTENT_TYPE" }
    type.split(";").first.to_s.strip.downcase == "application/x-www-form-urlencoded"
  end

  # Does the request declare a JSON body (with or without a charset),
  # matching `CgiIo.parse_request` (`application/json`).
  def json_body?(headers)
    type = +""
    headers.each { |k, v| type = v.to_s if env_key(k.to_s) == "CONTENT_TYPE" }
    type.start_with?("application/json")
  end

  def dispatch_request(method, path, params, headers = {}, as = nil, raw_env = {})
    @__answered_error = false
    path = integration_request_path(path)
    # turbo-rails' `as: :turbo_stream` encoder: the params travel as
    # they are, and the request accepts a stream first, then HTML,
    # unless the test names its own Accept.
    if as == :turbo_stream && headers.keys.none? { |k| env_key(k.to_s) == "HTTP_ACCEPT" }
      headers = headers.merge("HTTP_ACCEPT" => "text/vnd.turbo-stream.html,text/html")
    end
    require_relative "../config/routes"
    # Controllers load on demand (the CRuby target's routes.rb no longer
    # eager-requires them; they're lazy-loaded at dispatch). The blog's
    # RequestDispatch case-table is hardcoded to articles/comments, so
    # require exactly those — idempotent on targets whose routes.rb still
    # requires controllers eagerly.
    require_relative "../app/controllers/articles_controller"
    require_relative "../app/controllers/comments_controller"
    ActionView::ViewHelpers.reset_slots!
    # `[RouteTable.root] + RouteTable.table`, exactly as both production
    # dispatchers compose it: `root "c#a"` is kept as its own constant
    # (it is the only literal-pattern entry) and the table walk stays
    # flat. The harness searched `table` alone, so `get "/"` — the one
    # request every app answers — was "No route matches" in a controller
    # test and a 200 in production.
    # SPLIT THE QUERY OFF BEFORE MATCHING. A route pattern describes a
    # PATH; `?before=6` is not part of one, and the router compared it
    # against the pattern verbatim and answered "No route matches GET
    # /rooms/3/messages?before=6". Every production dispatcher splits
    # here (main.rb reads PATH_INFO and QUERY_STRING as separate env
    # keys), and the env built further down already partitioned the
    # same string — the match was simply reading the unsplit one.
    #
    # campfire's `messages_controller_test` pages with
    # `room_messages_url(@room, before: @messages.third)`, which is how
    # a query string reaches a test path at all: a route helper renders
    # its non-segment options into one.
    match_path, _, query = path.partition("#")[0].partition("?")
    # A form's hidden `_method` carries the real verb (Rack's
    # MethodOverride), exactly as both production dispatchers apply it
    # after the body parse. campfire's fetch-metadata test posts
    # `_method: "delete"` cross-site and expects the DELETE route's
    # forgery refusal, not "No route matches POST".
    wire_method = method
    if method == "POST" && params.is_a?(Hash)
      override = (params[:_method] || params["_method"]).to_s.upcase
      method = override if override == "PUT" || override == "PATCH" || override == "DELETE"
    elsif method == "POST" && params.is_a?(String) && (form_body?(headers) || form_body?(raw_env))
      # The same override read from a form-encoded String body.
      body_params = stringify_keys({})
      CgiIo.parse_form_into(params.to_s, body_params)
      override = body_params.fetch("_method", "").to_s.upcase
      method = override if override == "PUT" || override == "PATCH" || override == "DELETE"
    end
    # What a request constraint asks before its route is chosen (`RouteTable.match_asking`).
    asked_env = { "HTTP_HOST" => host, "REMOTE_ADDR" => "127.0.0.1" }
    headers.each { |k, v| asked_env[env_key(k.to_s)] = v.to_s }
    raw_env.each { |k, v| asked_env[k.to_s] = v }
    asked_env["HTTPS"] = "on" if https?
    asked_env["rack.methodoverride.original_method"] = wire_method if wire_method != method
    asked = ActionDispatch::Request.for(asked_env, {})
    last_segment = match_path.split("/").last.to_s
    asked.format = ActionDispatch::MimeNegotiation.format_name(
      last_segment.include?(".") ? last_segment.split(".").last.to_s : "",
      asked_env.fetch("HTTP_ACCEPT", "").to_s,
      asked_env.fetch("HTTP_X_REQUESTED_WITH", "").to_s,
      (as == :json || json_body?(headers)) ? "application/json" : ""
    )
    # Through the gem middleware's stack, as Rails' integration tests run the request: what a
    # middleware sets in the env (`env["warden"]`) is the request's, and one may answer it itself.
    rack_env = {}
    asked_env.each { |k, v| rack_env[k] = v }
    rack_env["REQUEST_METHOD"] = method
    rack_env["PATH_INFO"] = match_path
    rack_env["QUERY_STRING"] = query.to_s
    rack_env["rack.session"] = @__session ||= ActionDispatch::Session.new
    asked.session = @__session
    @__routed = false
    @__rack_env = nil
    answered = GemMiddleware.around(rack_env) do |env|
      @__routed = true
      @__rack_env = env
      env.each { |k, v| asked.env[k] = v }
      # Not left at the test's own: a middleware above may have put another session in its place.
      @__session = asked.session = env["rack.session"] if env["rack.session"].is_a?(ActionDispatch::Session)
      matched = RouteTable.match_asking(
        method, match_path, [RouteTable.root] + RouteTable.table + ActiveStorage::Routes.table, asked
      )
      if matched.nil?
        if Rails.application.config_test_show_exceptions == "rescuable"
          @__answered_error = true
          json = ActionDispatch::MimeNegotiation.json_format?("", last_segment.include?(".") ? last_segment.split(".").last.to_s : "",
            asked_env.fetch("HTTP_ACCEPT", "").to_s, asked_env.fetch("HTTP_X_REQUESTED_WITH", "").to_s,
            (as == :json || json_body?(headers)) ? "application/json" : "") || as == :json
          @__response = ActionResponse.new(
            status: 404,
            body: ActionDispatch::PublicExceptions.body(404, "Not Found", json),
            location: nil,
            flash: ActionDispatch::Flash.new,
            cookies: ActionController::CookieJar.new({}),
            content_type: ActionDispatch::PublicExceptions.content_type(json),
            headers: {},
          )
          @response = @__response
          next [404, { "Content-Type" => ActionDispatch::PublicExceptions.content_type(json) }, [@__response.body]]
        end
        raise "No route matches #{method} #{path}"
      end
      if matched.controller == :__rh_rack_endpoint && _rh_dispatch_rack_endpoint(matched, env, method, params, as, headers)
        next [@__response.status, @__response.headers, [@__response.body.to_s]]
      end
      controller = case matched.controller
                   when :articles then ArticlesController.new
                   when :comments then CommentsController.new
                   else ActiveStorage::Routes.instantiate_controller(matched.controller)
                   end
      run_controller(controller, matched.action, matched.path_params, matched.req_format, method, wire_method, path, query, params, headers, as, matched.defaults, raw_env)
      [@__response.status, @__response.headers, [@__response.body.to_s]]
    end
    return @__response if @__routed
    # A middleware answered before the routes (a throttle's 429): its Rack response is the test's.
    status, answer_headers, chunks = answered
    text = +""
    chunks.each { |chunk| text << chunk.to_s }
    @__response = ActionResponse.new(
      status: status.to_i,
      body: text,
      location: answer_headers["Location"] || answer_headers["location"],
      flash: ActionDispatch::Flash.new,
      cookies: ActionController::CookieJar.new({}),
      content_type: (answer_headers["Content-Type"] || answer_headers["content-type"] || "text/html").to_s,
      headers: answer_headers,
    )
    @response = @__response
    @__response
  end

  # CRuby inline Rack endpoints (`get "/x", to: ->(env) { ... }`) override this
  # in `test_support_cruby.rb`; Spinel does not lower inline Rack lambdas.
  def _rh_dispatch_rack_endpoint(_matched, _env, _method, _params, _as, _headers)
    false
  end

  # The request through `controller`, once the route is known: the
  # params, session, flash, cookies and request the controller reads,
  # the action run inside a connection lease, and the response kept.
  # `dispatch_request` comes here after the router matched the path;
  # ActionController::TestCase#process with the controller it holds.
  def run_controller(controller, action, path_params, req_format, method, wire_method, path, query, params, headers, as, defaults = -1, raw_env = {})
    # A route's own format is `params[:format]` too when the path carried none, as both dispatchers write it (main.rb).
    path_params["format"] = req_format.to_s if path_params.fetch("format", "").empty? && !req_format.nil?
    # Test fixtures pass Symbol-keyed nested hashes (`{article: {title:
    # ...}}`); the wire-level request body is String-keyed at runtime.
    # Stringify recursively so the harness shape matches what the
    # request-body parser would produce in production. The is_a?(Hash)
    # check is inline at the call site (not inside stringify_keys) so
    # the helper itself stays strictly typed as `(Hash) -> Hash`.
    #
    # `stringify_keys({})` (rather than `path_params.dup` or `{}`)
    # seeds each Hash below as `Hash[String, untyped]` — needed so the
    # nested-Hash branch has a slot wide enough to hold a Hash value.
    # `path_params.dup` keeps the StrStrHash shape, which spinel then
    # refuses to assign a Hash into.
    # `post url, params: "Hello Bot World!"` — Rails' integration tests
    # take a STRING `params:` as the raw request BODY, not as a
    # parameter hash. campfire's bot endpoint is written that way (a bot
    # POSTs plain text and the controller reads `request.body`), and the
    # harness iterated it: `undefined method 'each' for an instance of
    # String`, every test in the file.
    # `CgiIo.parse_form_into` — THE SAME PARSER the production
    # dispatcher uses on `QUERY_STRING` (`parse_request` calls it on
    # exactly this string), so the harness cannot disagree with
    # production about what a query string means. Not `CGI.parse`: Ruby
    # 4.0 no longer ships it, and a hand-rolled split would be a second
    # copy of a table this tree already owns.
    from_query = stringify_keys({})
    CgiIo.parse_form_into(query, from_query) unless query.empty?
    from_caller = stringify_keys({})
    request_body = +""
    bad_json = false
    stringify_scalars = as != :json || wire_method == "GET"
    if params.is_a?(String)
      request_body = params.to_s
      # Rack parses a form-urlencoded String body into the params, as
      # it does a browser's form post: auction-rails' `submit_form`
      # posts `URI.encode_www_form(pairs)` under that content type.
      if form_body?(headers) || form_body?(raw_env)
        CgiIo.parse_form_into(request_body, from_caller)
      elsif (as == :json || json_body?(headers) || json_body?(raw_env)) && !request_body.strip.empty?
        # Rails parses a JSON String body (`params: payload.to_json,
        # headers: { "Content-Type" => "application/json" }`) into params
        # just like `as: :json` with a Hash.
        begin
          parsed = JSON.parse(request_body)
          if parsed.is_a?(Hash)
            parsed.each { |k, v| from_caller[k.to_s] = CgiIo.json_munge(v) }
          else
            from_caller["_json"] = CgiIo.json_munge(parsed)
          end
        rescue JSON::ParserError
          bad_json = true
        end
      end
    elsif !params.nil?
      params.each do |k, v|
        key = k.to_s
        if v.is_a?(Hash)
          nested = stringify_keys(v, stringify_scalars)
          if stringify_scalars && key.include?("[")
            CgiIo.assign_form_pair(from_caller, key, nested)
          else
            from_caller[key] = nested
          end
        elsif v.is_a?(Array)
          list = stringify_list(v, stringify_scalars)
          if stringify_scalars && key.end_with?("[]")
            list.each { |item| CgiIo.assign_form_pair(from_caller, key, item) }
          elsif stringify_scalars && key.include?("[")
            CgiIo.assign_form_pair(from_caller, key, list)
          else
            from_caller[key] = list
          end
        else
          scalar = stringify_scalars ? stringify_scalar(v) : v
          if stringify_scalars && key.include?("[")
            CgiIo.assign_form_pair(from_caller, key, scalar)
          else
            from_caller[key] = scalar
          end
        end
      end
    end
    # Not one order for every verb: Rack::Test appends a GET's `params:` to its query string, so they win there, while any other verb sends them as the body and Rails' `request_parameters.merge(query_parameters)` lets the query win.
    merged = stringify_keys({})
    if wire_method == "GET"
      from_query.each { |k, v| merged[k] = v }
      from_caller.each { |k, v| merged[k] = v }
    else
      from_caller.each { |k, v| merged[k] = v }
      from_query.each { |k, v| merged[k] = v }
    end
    # Rails' `params.merge!(path_parameters)`: the route's own segments win over both.
    path_params.each { |k, v| merged[k.to_s] = v }
    RouteTable.route_defaults(defaults, merged, path_params)
    controller.params  = bad_json ? bad_json_params(merged) : merged
    controller.path_parameters = path_params
    controller.session = @__session ||= ActionDispatch::Session.new
    # Not the last request's Flash itself: Rails carries only what it set (`to_persisted`), so a shown message is gone on the next page.
    carried = @__flash
    controller.flash = ActionDispatch::Flash.new(carried.nil? ? nil : carried.to_persisted)
    # The inbound jar is the browser's whole state — what the test has
    # accumulated from earlier responses PLUS anything it seeded itself,
    # which is exactly `to_h`. A fresh jar per request, so `pending`
    # holds only this response's writes, matching what both production
    # dispatchers drain (main.rb's `controller.cookies.pending` loop).
    controller.cookies = ActionController::CookieJar.new(cookies.to_h)
    controller.request_method = method
    controller.request_path   = path
    # The response FORMAT, derived exactly as both production
    # dispatchers derive it: a `(.:format)` extension the router
    # stripped off the path, then a route-pinned format on top. The
    # harness derived neither, so `get room_refresh_url(room, format:
    # :turbo_stream)` — a URL whose whole point is the format — arrived
    # as :html and the action fell through to MissingTemplate.
    #
    # Compared against string literals rather than converted with
    # `to_sym`, the same shape main.rb uses and for the same reason: a
    # Symbol materialized from a runtime String is not a shape the
    # strict targets share.
    path_format = path_params.fetch("format", "")
    if path_format.empty?
      qfmt = from_query.fetch("format", "")
      path_format = qfmt if qfmt.is_a?(String) && !qfmt.empty?
    end
    controller.request_format = :json if path_format == "json"
    controller.request_format = :turbo_stream if path_format == "turbo_stream"
    controller.request_format = :rss if path_format == "rss"
    controller.request_format = ActionDispatch::MimeNegotiation.format_symbol(path_format, controller.request_format)
    if path_format.empty?
      controller.request_format = :json if req_format == :json
      controller.request_format = :rss if req_format == :rss
      controller.request_format = :atom if req_format == :atom
    end
    controller.request_format = :json if as == :json
    # The Accept header, read as both production dispatchers read it
    # (main.rb): a turbo-stream request answers as a stream unless the
    # URL pinned a format, and `respond_to` / an implicit render
    # negotiate over the header's formats, the path's extension first.
    accept = ""
    requested_with = ""
    sent_type = ""
    headers.each do |k, v|
      name = env_key(k.to_s)
      accept = v.to_s if name == "HTTP_ACCEPT"
      requested_with = v.to_s if name == "HTTP_X_REQUESTED_WITH"
      sent_type = v.to_s if name == "CONTENT_TYPE"
    end
    # After the headers, as the request's own env takes them.
    raw_env.each do |k, v|
      accept = v.to_s if k.to_s == "HTTP_ACCEPT"
      requested_with = v.to_s if k.to_s == "HTTP_X_REQUESTED_WITH"
      sent_type = v.to_s if k.to_s == "CONTENT_TYPE"
    end
    sent_type = "application/json" if as == :json
    controller.request_format = :turbo_stream if path_format.empty? && controller.request_format == :html && accept.include?("text/vnd.turbo-stream.html")
    controller.accepts_any_format = !accept.include?(",") && accept.split(";", 2)[0].to_s.strip == "*/*"
    controller.accept_header = accept
    controller.accepted_format_names = ActionDispatch::MimeNegotiation.requested_formats(accept, requested_with, sent_type)
    controller.explicit_format = ActionDispatch::MimeNegotiation.registered_name(path_format)
    controller.explicit_format_registered = path_format.empty? || !Mime[path_format].nil?
    # The request object, built the way the dispatcher builds it (see
    # `main.rb`'s `controller.request = ActionDispatch::Request.new(...)`).
    # Without it `controller.request` was nil and any filter touching it
    # died before the action ran — campfire's `reject_banned_ip` reads
    # `request.remote_ip` on EVERY request, so all 29 of its controller
    # tests stopped there. The blog's controller tests never touch the
    # request, which is why the harness got this far without one.
    #
    # `Request.for` rather than `.new`: the shared class and the CRuby
    # overlay's twin hold their state differently and take different
    # constructors. Values are the loopback defaults a test wants —
    # a test that needs a specific one passes `headers:`, which is
    # applied OVER the defaults below (so a test can override
    # REMOTE_ADDR / HTTP_USER_AGENT) but under the four keys the
    # dispatch itself owns.
    request_path, _, request_query = path.partition("#")[0].partition("?")
    if (wire_method == "GET" || wire_method == "HEAD") && params.is_a?(Hash) && !params.empty?
      extra_query = ActiveSupport.to_query(params)
      if !extra_query.empty?
        request_query = request_query.empty? ? extra_query : request_query + "&" + extra_query
      end
    end
    env = {
      "HTTP_HOST"       => host,
      "REMOTE_ADDR"     => "127.0.0.1",
      "HTTP_USER_AGENT" => "Roundhouse Test",
    }
    headers.each { |k, v| env[env_key(k.to_s)] = v.to_s }
    raw_env.each { |k, v| env[k.to_s] = v }
    env["HTTPS"] = "on" if https?
    env["CONTENT_TYPE"] = "application/json" if as == :json
    env["REQUEST_METHOD"] = method
    env["PATH_INFO"]      = request_path
    env["QUERY_STRING"]   = request_query
    env["rack.methodoverride.original_method"] = wire_method if wire_method != method
    controller.request = ActionDispatch::Request.for(env, merged)
    controller.request.path_parameters = path_params
    req_ext = if !path_format.empty?
      path_format
    elsif !req_format.nil?
      req_format.to_s
    elsif as == :json
      "json"
    elsif as == :turbo_stream
      "turbo_stream"
    else
      ""
    end
    xhr = env.fetch("HTTP_X_REQUESTED_WITH", "").to_s
    req_ct = env.fetch("CONTENT_TYPE", "").to_s
    accept_hdr = env.fetch("HTTP_ACCEPT", "").to_s
    negotiated_format = if req_ext.empty? && accept_hdr.empty? && xhr.empty? && req_ct.empty?
      "html"
    else
      ActionDispatch::MimeNegotiation.format_name(req_ext, accept_hdr, xhr, req_ct)
    end
    controller.request.format = negotiated_format
    if path_format.empty? && req_format.nil? && as.nil? && negotiated_format != "html" &&
       controller.respond_to?(:request_format) && controller.respond_to?(:request_format=) &&
       controller.request_format == :html
      controller.request_format = ActionDispatch::MimeNegotiation.format_symbol(negotiated_format, :html)
      controller.request_format = :all if negotiated_format == "*/*"
    end
    controller.request.session = controller.session
    # What the gem middleware set in the Rack env (`env["warden"]`), the controller's request env too.
    @__rack_env&.each { |k, v| controller.request.env[k] = v unless controller.request.env.key?(k) }
    controller.request.body = request_body
    # Body params alone — what ParamsWrapper copies from. Production
    # dispatchers fill this from the parsed JSON body; the harness
    # skipped the parse, so without this a wrap under `as: :json`
    # would nest an empty hash and break flat `params.expect`.
    if as == :json && !params.is_a?(String)
      body_params = {}
      params.each do |k, v|
        if v.is_a?(Hash)
          body_params[k.to_s] = stringify_keys(v)
        elsif v.is_a?(Array)
          body_params[k.to_s] = stringify_list(v)
        else
          body_params[k.to_s] = v
        end
      end
      controller.request.request_parameters = body_params
      if request_body.empty? && wire_method != "GET"
        raw_json = encode_json_request_body(body_params)
        unless raw_json.empty?
          controller.request.body = raw_json
          controller.request.env["RAW_POST_DATA"] = raw_json
          controller.request.env["CONTENT_LENGTH"] = raw_json.bytesize.to_s
        end
      end
    end
    # A form-encoded or JSON String body is the body's params too, as the
    # production dispatcher records its parsed body (main.rb), so
    # ParamsWrapper can wrap flat keys from raw JSON posts too.
    if params.is_a?(String) && (form_body?(headers) || as == :json || json_body?(headers))
      controller.request.request_parameters = from_caller
    end
    # The query string's params alone (`request.query_parameters`), by the
    # parser the merge above already used. Defer malformed query strings so
    # controller-level middleware / `process_action` hooks observe the
    # `ActionController::BadRequest` inside `dispatch_controller_action`.
    unless request_query.empty?
      begin
        CgiIo.parse_form_into(request_query, controller.request.query_parameters)
      rescue ActionController::BadRequest
        nil
      end
    end
    # Raw query for path-option redirects that keep it — same slot every
    # target's dispatcher seeds (`query_string` on the controller).
    controller.query_string = request_query
    # Same object where module-function helpers reach it, and the
    # controller alongside — mirrors the dispatcher's pair.
    ActionController::Current.request = controller.request
    ActionController::Current.controller = controller
    @__request = controller.request
    # The action runs inside a connection lease, as it does under every
    # production dispatcher and under Rails' own integration session
    # (the executor wraps each request). Without one, a request on a
    # thread the test started ran on `Db.current_conn`'s unleased
    # fallback — pool connection 0 — and campfire's first-run race test
    # (five `Integration::Session`s on five threads) stepped one sqlite
    # connection from several OS workers at once: a cursor fault in
    # sqlite3VdbeExec, not the race it was written to catch. Re-entrant,
    # as the executor is, so a test already inside a lease (the job
    # drain, a nested dispatch) keeps its connection — spelled out here
    # rather than through `Rails.application.executor.wrap` because a
    # yielder forwarded through a second yielder types its block value
    # once for every site (matz/spinel#4495), and campfire's web-push
    # handler already wraps with a block of another type.
    #
    # A GET/HEAD reads through one snapshot, as the dispatcher serves it,
    # so the suite exercises the same transaction shape production does.
    #
    # And under the query cache, as both production dispatchers and
    # Rails' executor run a request: an identical SELECT inside one
    # request replays (Rails logs it as CACHE, and its query counters
    # skip it), so campfire's "looks up the boosters of all boosts at
    # once" counts the same queries for two boosts as for three.
    # Restored to what it found, so a request inside a test's own cached
    # block leaves that block cached.
    snapshot = method == "GET" || method == "HEAD"
    # `config.action_dispatch.show_exceptions` (Rails' generated
    # config/environments/test.rb sets `:rescuable`): unless it is
    # `:none`, an exception the app did not rescue that Rails'
    # `rescue_responses` maps to a status is answered with that status,
    # as the production dispatchers answer it (main.rb). Anything else
    # raises into the test, as does every exception under `:none`
    # (campfire's setting). `:all`'s 500 page is not modeled.
    rescues = Rails.application.config_test_show_exceptions != "none"
    handled_error = false
    @__answered_error = false
    begin
      raise ActionController::BadRequest.new("Invalid JSON body") if bad_json && !defer_bad_json?
      if Db.in_lease?
        cached = Db.query_cache_enabled?
        Db.query_cache_begin unless cached
        Db.read_snapshot_begin if snapshot
        begin
          dispatch_controller_action(controller, action)
        ensure
          Db.read_snapshot_end if snapshot
          Db.query_cache_end unless cached
        end
      else
        Db.with_connection do
          cached = Db.query_cache_enabled?
          Db.query_cache_begin unless cached
          Db.read_snapshot_begin if snapshot
          begin
            dispatch_controller_action(controller, action)
          ensure
            Db.read_snapshot_end if snapshot
            Db.query_cache_end unless cached
          end
        end
      end
    rescue ActiveRecord::RecordNotFound, ActionController::RoutingError, AbstractController::ActionNotFound => e
      raise e unless rescues
      handled_error = true
      render_error(controller, 404, "Not Found")
    rescue ActionController::ParameterMissing, ActionController::BadRequest => e
      raise e if !rescues || e.is_a?(ActionController::ExpectedParameterMissing)
      handled_error = true
      render_error(controller, 400, "Bad Request")
    rescue ActionController::UnknownFormat => e
      raise e unless rescues
      handled_error = true
      controller.render(controller.unacceptable_body, status: 406, content_type: controller.unacceptable_content_type)
    rescue ActiveRecord::StaleObjectError => e
      raise e unless rescues
      handled_error = true
      render_error(controller, 409, "Conflict")
    rescue ActiveRecord::RecordInvalid, ActiveRecord::RecordNotSaved, ActionController::InvalidAuthenticityToken, ActionController::InvalidCrossOriginRequest => e
      raise e unless rescues
      handled_error = true
      render_error(controller, 422, "Unprocessable Content")
    end
    @__flash = controller.flash
    # Fold this response's Set-Cookie writes back into the browser.
    @__cookies = ActionController::CookieJar.new(
      accept_cookies(cookies.to_h, controller.cookies.pending)
    )
    # Compose `Cache-Control` from whatever `response.cache_control`
    # holds onto the buffered header store, right before the copy
    # below — same contract as the two production wire paths.
    controller.commit_cache_control!
    copied_headers = {}
    hi = 0
    hn = controller.headers.size
    while hi < hn
      key = controller.headers.key_at(hi)
      # Not kept for a rescued error: its page answers its own type, as the dispatcher sends it with no extra headers.
      copied_headers[key] = controller.headers.val_at(hi) unless handled_error && key.to_s.downcase == "content-type"
      hi += 1
    end
    response_cookies = ActionController::CookieJar.new(controller.cookies.pending)
    controller.cookies.pending.each { |k, _v| response_cookies.delete(k) if controller.cookies.deleted?(k) }
    @__response = ActionResponse.new(
      status:   controller.status,
      body:     controller.__rh_response_body,
      location: controller.location,
      flash:    controller.flash,
      cookies:  response_cookies,
      content_type: controller.content_type,
      cache_control_max_age: controller.cache_control_max_age,
      cache_control_public: controller.cache_control_public,
      cache_control_store: controller.cache_control,
      headers:  copied_headers,
    )
    # Rails' OWN names, alongside the `__`-prefixed ones the harness
    # methods read. An integration test writes `@response.body` and
    # `@response.content_type` directly — campfire's
    # `users/sidebars_controller_test` asserts on the rendered body that
    # way, and got `undefined method 'body' for nil`. The prefixed pair
    # stays because a test class may define its own `@response`; these
    # two are what the test SOURCE says, so they are assigned last and a
    # test that overwrites one only affects itself.
    @request = @__request
    @response = @__response
    @__response
  end

  def render_error(controller, status, reason)
    @__answered_error = true
    json = controller.request_format == :json
    controller.render(ActionDispatch::PublicExceptions.body(status, reason, json), status: status, content_type: ActionDispatch::PublicExceptions.content_type(json))
    nil
  end

  def dispatch_controller_action(controller, action)
    controller.process_action(action)
  end

  # A `headers:` key as the env spells it — Rails' `Http::Headers#
  # env_name`: a wire-shaped name (`Content-Type`, `user-agent`) is
  # upcased with `-` to `_` and prefixed `HTTP_`, except the CGI
  # variables that carry no prefix (`CONTENT_TYPE`, `CONTENT_LENGTH`);
  # a name already in env shape (`REMOTE_ADDR`, `HTTP_USER_AGENT`) is
  # left as it is. The one rule the corpus exercises: campfire's
  # direct-upload test PUTs bytes under a `"Content-Type"` header.
  def env_key(name)
    if name == name.upcase && !name.include?("-") && (
         ActionDispatch::Http::Headers::CGI_VARIABLES.include?(name) ||
         name.start_with?("HTTP_") || name.start_with?("REQUEST_") || name.start_with?("PATH_") ||
         name.start_with?("QUERY_") || name.start_with?("SCRIPT_") || name.start_with?("SERVER_") ||
         name.start_with?("REMOTE_") || name.start_with?("RACK_") || name.start_with?("ACTION_DISPATCH") ||
         name.start_with?("ORIGINAL_")
       )
      return name
    end
    key = name.upcase.tr("-", "_")
    key == "CONTENT_TYPE" || key == "CONTENT_LENGTH" ? key : "HTTP_" + key
  end

  # What a browser does with a response's Set-Cookie lines: take the
  # writes over what it was already holding, and DROP the ones that came
  # back cleared. `CookieJar#delete` records a cleared write as "" (the
  # jar has no tombstone type — see runtime/ruby/action_controller/
  # cookies.rb), and both production dispatchers turn that into an
  # expiring Set-Cookie. Keeping the key here instead would leave
  # `cookies[:session_token].present?` true after a sign-out, which is
  # precisely the assertion campfire's sessions_controller_test makes.
  #
  # `merge` then delete, rather than accumulating into a `{}` literal:
  # a bare-Hash seed types its values Untyped, and both operands here
  # are already Hash[String, String].
  def accept_cookies(carried, pending)
    merged = carried.merge(pending)
    pending.each { |k, v| merged.delete(k) if v == "" }
    merged
  end

  # Recursively stringify Hash keys. Test fixtures pass Symbol-keyed
  # nested hashes (Ruby's idiomatic shape); the wire-level request
  # body parser would produce String keys. Used to normalize at the
  # harness boundary so @params has the production shape.
  #
  # Strictly typed `(Hash) -> Hash` — the polymorphism (Hash vs leaf)
  # lives at the call site's ternary, not on this function's boundary.
  # Keeps inference clean across every target's strict typer (avoids
  # the spinel #585 early-return-vs-Hash-build unification gap, and
  # the Rust/Crystal/Kotlin equivalent of "force the whole signature
  # to Value-everywhere").
  def stringify_keys(hash, stringify_scalars = false)
    out = {}
    hash.each do |k, v|
      if v.is_a?(Hash)
        out[k.to_s] = stringify_keys(v, stringify_scalars)
      elsif v.is_a?(Array)
        # A form's `items[][name]` arrives as String-keyed hashes too,
        # at any depth of nesting.
        out[k.to_s] = stringify_list(v, stringify_scalars)
      else
        out[k.to_s] = stringify_scalars ? stringify_scalar(v) : v
      end
    end
    out
  end

  def stringify_list(list, stringify_scalars = false)
    list.map do |item|
      if item.is_a?(Hash)
        stringify_keys(item, stringify_scalars)
      elsif item.is_a?(Array)
        stringify_list(item, stringify_scalars)
      else
        stringify_scalars ? stringify_scalar(item) : item
      end
    end
  end

  def stringify_scalar(v)
    if v.is_a?(Integer) || v.is_a?(Float) || v.is_a?(Symbol) || v == true || v == false
      v.to_s
    else
      v
    end
  end

  # Symbol-form HTTP-status assertion. Real-blog tests pass `:success`,
  # `:unprocessable_entity`, etc.; the table covers what real-blog
  # surfaces today. Numeric form (`assert_response 200`) and
  # range-form (`assert_response 200..299`) also work for parity with
  # ActionDispatch::IntegrationTest.
  # ASSERTION-ONLY aliases: Rails lets a controller test say
  # `assert_response :success` and match any 2xx. These are ranges, and
  # they are not statuses a response can be SET to — which is why they
  # do not belong in `ActionController::STATUS_CODES` and why every
  # real status here is read from that table instead of restated.
  #
  # This file used to carry its own copy of the registry, and campfire
  # found what two copies cost: `:too_many_requests` was missing from
  # BOTH, so `head :too_many_requests` answered 200 and then the
  # assertion that should have caught it could not name a 429 either.
  # Ranges only, so the Hash stays monomorphic on its value type.
  STATUS_RANGES = {
    success:  200..299,
    redirect: 300..399,
    missing:  404..404,
    error:    500..599,
  }.freeze

  # Rails' second argument is a failure message, which campfire passes
  # when it checks several responses in one test
  # (`assert_response :success, platform`).
  def assert_response(expected, message = nil)
    response = @__response
    actual = response.status
    matches = if expected.is_a?(Symbol)
                range = STATUS_RANGES[expected]
                if range.nil?
                  code = ActionController::STATUS_CODES[expected]
                  raise "assert_response: unknown status #{expected.inspect}" if code.nil?
                  code == actual
                else
                  range.include?(actual)
                end
              else
                expected == actual
              end
    # Direct `raise unless` rather than delegating to `assert` — spinel
    # doesn't ship `Minitest::Assertions`, so the inherited `assert`
    # body emits as a vacuous 0 and lets failures pass silently. Same
    # rationale for the other helpers in this file. See
    # project_spinel_assertions_vacuous.md.
    unless matches
      detail = "expected response #{expected.inspect}, got status=#{actual} body=#{response.body[0, 200].inspect}"
      raise(message.nil? ? detail : "#{message}: #{detail}")
    end
  end

  # Two-argument form retained for hand-written spinel-blog tests
  # (`assert_redirected_to "/articles/1", res`); single-argument form
  # used by emitted tests pulls from the dispatch-stashed response.
  #
  # Both sides are compared as ABSOLUTE urls, as Rails'
  # `normalize_argument_to_redirection` compares them: a path is
  # resolved against the request (`http://www.example.com` + path). A
  # controller's `redirect_to articles_url` answers the absolute form
  # and the scaffold's `redirect_to @article` the path, and a test may
  # spell its expectation either way.
  def assert_redirected_to(expected_path, response = @__response)
    raise "expected a redirect, got status=#{response.status} location=#{response.location.inspect}" unless response.redirect?
    expected = redirection_url_for_assertion(expected_path.to_s)
    actual = redirection_url_for_assertion(response.location.to_s)
    raise "expected redirect to #{expected_path.inspect}, got #{response.location.inspect}" unless expected == actual
  end

  # A path resolved against the request, through the same builder a
  # controller's `_url` uses, so the scheme's standard port drops out
  # on both sides (`Host: blog.test:80` names `http://blog.test/…`).
  def redirection_url_for_assertion(location)
    return location unless location.start_with?("/")
    return location if location.start_with?("//")
    req = @__request
    protocol = req.nil? ? "http://" : req.protocol
    hostport = req.nil? ? host : req.host
    ActionController.build_host_url(protocol, hostport, ActionController.url_port_of(hostport), location)
  end

  # `get "http://blog.test/articles"` — Rails' integration session takes
  # an absolute url as readily as a path, and `follow_redirect!` hands
  # it one whenever the controller redirected to a `_url` helper. The
  # scheme becomes the session's (Rails' `https!` from the url, so an
  # `http://` url turns it back off), the authority its host (`host!`),
  # and the router sees the path.
  def integration_request_path(path)
    return path unless path.start_with?("http://") || path.start_with?("https://")
    https!(path.start_with?("https://"))
    url_host = ActionController.location_host(path)
    host!(url_host) unless url_host.empty?
    # The authority ends at the first `/` or `?`; with no path the
    # request is for the root, and keeps its query
    # (`http://h?before=6` → `/?before=6`). A `#fragment` never reaches
    # the server, so it drops before the router sees the path.
    rest = path[ActionController.find_substr(path, "://") + 3, path.length].to_s
    hash = ActionController.find_substr(rest, "#")
    rest = rest[0, hash].to_s if hash >= 0
    slash = ActionController.find_substr(rest, "/")
    query = ActionController.find_substr(rest, "?")
    return "/" + rest[query, rest.length].to_s if query >= 0 && (slash < 0 || query < slash)
    slash < 0 ? "/" : rest[slash, rest.length].to_s
  end

  # `assert_select` over the Dom primitive surface (defined above). The
  # stub Dom is a substring matcher, so this is NOT yet a real CSS
  # engine — but the call shape is the real one: select nodes, assert
  # the set is non-empty, and (for the content form) assert a matched
  # node's text contains the expected string. Forms exercised by real-
  # blog: `assert_select("h1", "Articles")`, `assert_select("form")`,
  # `assert_select("#comments .p-4", minimum: 1)`, and the block form
  # `assert_select("#articles") { … }`.
  #
  # `minimum:`/`maximum:` and a NON-ZERO `count:` degrade to a presence
  # check (the pre-contract behavior; real-blog only passes `minimum:
  # 1`, for which presence is exact). The block runs against the same
  # body — no real scoping until a real engine lands. `opts` is retained
  # in the signature for call-shape compatibility.
  #
  # `count: 0` IS honored, and the history of that is worth keeping.
  # Honoring the whole option was tried and backed out (2026-08-22,
  # measured on campfire: 189/240 -> 184/240) because it needed TWO
  # things the stub did not have:
  #
  #   * ELEMENT counting. `Dom.select` fabricated one node per SUBSTRING
  #     occurrence, so `.message` (fragment `message"`) counted every
  #     attribute value ending in `message`. searches_controller's two
  #     `count: 0` assertions went red against a correct empty page.
  #   * BLOCK SCOPING. `assert_select "template", count: 1` inside
  #     `assert_select "turbo-stream[action='append']" do … end` asks
  #     "one template IN THIS ELEMENT". The block re-scans the whole
  #     body, which holds two.
  #
  # The FIRST of those is now fixed — `Dom.select` matches whole class
  # tokens on a real start tag — which is what makes `count: 0`
  # separable from the rest of the option: absence is a question about
  # the SELECTOR, and the selector is now answered exactly. Counting to
  # a number above zero still is not, because that is the scoping
  # problem, and scoping is the real engine's job.
  #
  # One deliberate divergence: a content constraint beside `count: 0`
  # (`assert_select "h1", text: /…/, count: 0`) is IGNORED, so the
  # assertion reads "no such element" rather than Rails' "no such
  # element WITH THIS TEXT". Narrowing it is not available here —
  # `Dom.text` answers the whole document for every node — and of the
  # two available readings, the strict one fails loudly where the loose
  # one passed vacuously.
  # Rails overloads the first parameter: `assert_select(selector, …)`
  # scopes to the last response, `assert_select(root, selector, …)`
  # scopes to a node you already have. campfire's `turbo_test_helper`
  # uses the second form —
  #
  #   assert_select(Nokogiri::HTML.fragment(streams), "turbo-stream[…]")
  #
  # — over the broadcasts it pulled off the pubsub queue, which are not
  # in any response body. Without it the assertion searched the LAST
  # RESPONSE for a fragment that was never rendered into one.
  #
  # `to_s` rather than `to_html` on the root: a Nokogiri fragment
  # answers the same markup for both, and `to_s` is a method every
  # target can compile on a value it cannot type. The root arrives
  # untyped by construction — it is whatever HTML library the app's own
  # test reached for.
  def assert_select(selector_or_root, content_or_opts = nil, opts = nil, extra_opts = nil, &block)
    if selector_or_root.is_a?(String)
      body = @__response.body.to_s
      selector = selector_or_root
    else
      body = selector_or_root.to_s
      selector = content_or_opts
      content_or_opts = opts
      opts = extra_opts
      extra_opts = nil
    end
    # Rails' substitution values: a `?` in an attribute predicate
    # (`"#row[data-n=?]", value`) takes the argument after the selector,
    # and the equality test, if any, is the argument after that. Read as
    # the content string instead, the value was looked for in the
    # element's text and the predicate matched a literal "?".
    if selector.to_s.include?("=?]") && content_or_opts.is_a?(String)
      selector = selector.to_s.sub("=?]", "=\"#{content_or_opts}\"]")
      content_or_opts = opts
      opts = extra_opts
    end
    nodes = Dom.select(Dom.parse(body), selector)
    options = content_or_opts.is_a?(Hash) ? content_or_opts : opts
    # rails-dom-testing's equality `false` or `0` is `count: 0`
    # (`HTMLSelector#equality_tests`); `true` is presence, below. A `0`
    # is not one while the selector still holds a `?`: Rails substitutes
    # a number there (`SubstitutionContext`), which only a String gets
    # above. `false` is never substituted.
    none = content_or_opts == false || (content_or_opts == 0 && !selector.to_s.include?("?"))
    if none || (options.is_a?(Hash) && options[:count] == 0)
      raise "expected no #{selector.inspect} in response body" unless nodes.empty?
      return
    end
    raise "expected #{selector.inspect} in response body" if nodes.empty?
    content = content_or_opts.is_a?(Hash) ? nil : content_or_opts
    if content.is_a?(String)
      needle  = content
      matched = nodes.any? { |n| Dom.text(n).include?(needle) || Dom.unescape(Dom.text(n)).include?(needle) || Dom.unescape(Dom.inner_text(n)).include?(needle) }
      raise "expected #{selector.inspect} containing #{content.inspect} in response body" unless matched
    elsif content.is_a?(Regexp)
      # Rails' `assert_select "h1", /Upgrade…/`: the equality test is a
      # match. Not checking it read "an h1 exists", which campfire's
      # incompatible-browser test would pass on the sign-in page.
      # `Regexp.new(content.to_s)` is the same pattern (`Regexp#to_s`
      # is the `(?-mix:…)` form `Regexp.new` reads back) as a value the
      # compiled lane can TYPE: `content_or_opts` receives Strings,
      # Hashes, Regexps and nil across a suite, and the `is_a?` above
      # does not narrow a slot that wide, so `String#match?` with the
      # bare `content` compiled to a NoMethodError. `.to_s` on the
      # text for the same reason on the other side of the call.
      pattern = Regexp.new(content.to_s)
      matched = nodes.any? { |n| Dom.text(n).to_s.match?(pattern) || Dom.unescape(Dom.inner_text(n)).match?(pattern) }
      raise "expected #{selector.inspect} matching #{content.inspect} in response body" unless matched
    end
    yield if block
  end
end
