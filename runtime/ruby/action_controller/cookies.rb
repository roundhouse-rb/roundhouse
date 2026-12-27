# frozen_string_literal: true
# Controller-level cookie access — Rails' `cookies` CookieJar. `cookies[:k]`
# reads the inbound cookie; `cookies[:k] = v` records a write the dispatcher
# serializes as Set-Cookie, and `cookies.permanent[:k] = v` records one that
# expires twenty years out, as Rails' does.
#
# Ruby-family only, like current.rb beside this file: a CookieJar-typed field
# on Base must NOT transpile to the strict targets (they don't exercise
# cookies), so it lives in a reopen outside the strict-target tables rather
# than in the universal base.rb. Required by the action_controller.rb
# aggregator, which the ruby/jruby/spinel trees follow (the strict targets
# emit their runtime from tables and never see it).
#
# Keys normalize to String — exactly as ActionDispatch::Session does — so
# both CRuby's symbolized inbound cookies and spinel's string-keyed
# `Tep.str_hash` route through one store. This replaces the former CRuby-only
# overlay CookieJar; one typed implementation now serves all three ruby-family
# targets.
require_relative "../active_support_ext"

module ActionController
  class CookieJar
    # rack's `parse_cookies_header`: each `name=value` of a `Cookie:` header, the value's `+` and `%XX` unescaped, the first of a
    # repeated name kept; a bare name, which rack keeps as nil, is left out and reads nil from the jar alike.
    # Not `Rack::Utils.parse_cookies`: a tree without the rack gem (JRuby's run outside Bundler) loads this file, and
    # the ruby family's `rack_utils` is that gem.
    def self.parse_header(header)
      out = {}
      return out if header.empty?
      header.split(";").each do |pair|
        pair = pair.strip
        eq = pair.index("=")
        next if eq.nil?
        # Not unescaped: `%5F_Host-x` would read as `__Host-x`, a name the browser guards.
        name = pair[0, eq].strip
        value = unescape_component(pair[eq + 1, pair.length - eq - 1].strip)
        out[name] = value unless name.empty? || out.key?(name)
      end
      out
    end

    def self.unescape_component(s)
      out = +""
      i = 0
      n = s.bytesize
      while i < n
        b = s.getbyte(i)
        hi = i + 2 < n ? hex_value(s.getbyte(i + 1)) : -1
        lo = i + 2 < n ? hex_value(s.getbyte(i + 2)) : -1
        if b == 37 && hi >= 0 && lo >= 0
          out << (hi * 16 + lo).chr
          i += 3
        else
          out << (b == 43 ? " " : b.chr)
          i += 1
        end
      end
      out.force_encoding("UTF-8")
    end

    def self.hex_value(b)
      return b - 48 if b >= 48 && b <= 57
      return b - 55 if b >= 65 && b <= 70
      return b - 87 if b >= 97 && b <= 102
      -1
    end

    def initialize(inbound = {})
      @inbound = {}
      @out = {}
      @flag_httponly = {}
      @flag_samesite = {}
      @flag_secure = {}
      @flag_expires = {}
      @flag_path = {}
      @flag_domain = {}
      @flag_max_age = {}
      @deleted = {}
      @discard = false
      @host = ""
      # Copy via `.each` (pair iteration), not `.keys`: the inbound hash is
      # the request's `Tep.str_hash` (a `Hash.new("")`), whose `.keys`
      # intrinsic yields a null array through the loosely-typed `req.cookies`
      # accessor. `.each` normalizes Symbol keys (CRuby) to String so both
      # the symbolized CRuby inbound and spinel's string-keyed hash share
      # one store.
      inbound.each { |k, v| @inbound[k.to_s] = v }
    end

    # A missing cookie reads as "" (not nil): every call site coerces with
    # `.to_s`, and a non-null String keeps the value off spinel's nullable-
    # String path (where `cookies[k].to_s.split(",")` otherwise yields a
    # null array). Rails returns nil here; "" is equivalent under `.to_s`.
    def [](key)
      raw(key)
    end

    def []=(key, value)
      raw_set(key, value)
    end

    # `cookies.permanent[:k] = v` — a view whose writes carry Rails'
    # twenty-year expiry. This returned `self` until 2026-10-06, which
    # made every "permanent" cookie a session cookie: campfire's sign-in
    # ended when the browser closed (found running the Deccan Queen on
    # Rails chat room). A view for the same reason `signed` is one: it
    # keeps this jar's stores single-assignment.
    def permanent
      ActionController::PermanentCookieJar.new(self)
    end

    # `cookies.signed[:k]` — a view that signs on the way out and
    # verifies on the way in, delegating storage back here so a write
    # through it lands in the same pending map the dispatcher
    # serializes. Rails hands back a distinct jar object too.
    #
    # A view rather than a flag on this object: a second CookieJar
    # sharing @inbound/@out by assignment widened their element type —
    # the ivars are seeded from a `{}` literal, so a second assignment
    # from a parameter left spinel inferring a poly hash, and `to_h`'s
    # `merge` then had no arm (a NoMethodError at runtime, which is what
    # the spinel framework test caught and `cargo test` could not).
    # Delegation keeps every ivar single-assignment and concrete.
    def signed
      ActionController::SignedCookieJar.new(self)
    end

    # `cookies.encrypted[:k]`: the same delegation as `signed`, through
    # AES-256-GCM rather than an HMAC (ActionController::MessageEncryptor).
    # Its reads answer the value as JSON gives it back, so this is the
    # view that reads the session cookie: Action Cable connections
    # authorize with `cookies.encrypted[Rails.application.config
    # .session_options[:key]]`.
    def encrypted
      ActionController::EncryptedCookieJar.new(self)
    end

    # Storage, under the signing view above. `[]`/`[]=` are the same
    # pair without signing.
    def raw(key)
      k = key.to_s
      # @out wins whenever the KEY is present, not whenever its value is
      # non-empty: `delete` records a cleared write as "", and falling
      # through on emptiness would read the deleted cookie's inbound
      # value straight back (the shape cookies_test's
      # delete-from-inside-each guards).
      return @out[k] if @out.key?(k)
      return @inbound[k] if @inbound.key?(k)
      ""
    end

    # `.to_s` on the way in, because a cookie value is a String on the
    # wire and nowhere else — Rails serializes the same way. Without it
    # `cookies.permanent[:last_room] = @room.id` (campfire's
    # TrackedRoomVisit, and the test that seeds the same cookie) puts an
    # Integer into a map the strict typer and every reader here treat as
    # String→String.
    #
    # Returns the STORED string, not the argument. Ruby evaluates `x[k] =
    # v` to `v` by language rule whatever the method returns, so nothing
    # observes the difference — and it keeps this pair off the untyped
    # ledger, which a `-> untyped` return would have joined for no gain.
    # The key spelled once: a Symbol key (`cookies.permanent[:last_room]`)
    # built a new String for each of the three reads.
    def raw_set(key, value)
      k = key.to_s
      @deleted.delete(k)
      @out[k] = value.to_s
      @out[k]
    end

    def record_flags(key, httponly, same_site, secure)
      k = key.to_s
      @flag_httponly[k] = httponly ? "1" : ""
      ss = same_site.to_s
      ss = "Lax" if ss == "lax" || ss == "Lax"
      ss = "Strict" if ss == "strict" || ss == "Strict"
      ss = "None" if ss == "none" || ss == "None"
      @flag_samesite[k] = ss
      @flag_secure[k] = secure ? "1" : ""
      k
    end

    # What a write's options Hash says beside its value. The ruby family's `cookie_attributes.rb` reads the rest of Rails' options.
    def record_options(key, options)
      ss = options.key?(:same_site) ? options[:same_site].to_s : "Lax"
      record_flags(key, options[:httponly] == true, ss, options[:secure] == true)
      expires = options[:expires]
      record_expires(key, expires) if expires.is_a?(Time)
      key.to_s
    end

    # The host of the request the jar is for, which `domain: :all` reads. Not the parked request's: a gem above the controller
    # writes before this request is parked, while the one before it still is.
    def for_host(host)
      @host = host
      self
    end

    # A write replaces the options of the one before it.
    def forget_options(key)
      k = key.to_s
      @flag_httponly.delete(k)
      @flag_samesite.delete(k)
      @flag_secure.delete(k)
      @flag_path.delete(k)
      @flag_domain.delete(k)
      @flag_max_age.delete(k)
      @flag_expires.delete(k)
      k
    end

    # Whether the jar already holds this value. Rails sends nothing for a write of it that sets no expiry: it would end a permanent
    # cookie with the browser.
    def holds?(key, text)
      k = key.to_s
      return false if @deleted.key?(k)
      return @out[k] == text if @out.key?(k)
      @inbound.key?(k) && @inbound[k] == text
    end

    # Not on by default: Rails writes HttpOnly on its session cookie, and on another only where `httponly:` asks for it.
    def flag_httponly?(key)
      @flag_httponly[key.to_s] == "1"
    end

    # Rails' `cookies_same_site_protection`, Lax by default.
    def flag_samesite(key)
      k = key.to_s
      return "Lax" unless @flag_samesite.key?(k)
      @flag_samesite[k].to_s
    end

    def flag_secure?(key)
      @flag_secure[key.to_s] == "1"
    end

    # Marks a write as permanent; the `permanent` views call it after
    # storing the value.
    def record_permanent(key)
      k = key.to_s
      @flag_expires[k] = ActionController::CookieJar.permanent_expires
      k
    end

    # The `Expires` a permanent write recorded, as an HTTP date; "" for a
    # cookie that ends with the browser session, which is every write
    # that didn't go through `permanent`.
    def flag_expires(key)
      @flag_expires[key.to_s].to_s
    end

    # `20.years.from_now`, which is what Rails' permanent jar writes,
    # formatted the way Rack writes `expires=`. A calendar twenty years
    # rather than a count of seconds, as ActiveSupport's `years` is.
    def self.permanent_expires
      n = Time.now.utc
      Time.utc(n.year + 20, n.month, n.day, n.hour, n.min, n.sec).strftime("%a, %d %b %Y %H:%M:%S GMT")
    end

    # Removing a cookie is recorded as an empty write; the dispatcher emits a
    # cleared Set-Cookie. (No separate tombstone type keeps @out a plain
    # String→String map for the strict typer.)
    # Rails' `delete(key, options)`: the options scope the clearing cookie (`path:`, `domain:`), which this jar writes
    # at the default scope only.
    def delete(key, options = {})
      held = raw(key)
      @out[key.to_s] = ""
      @flag_expires.delete(key.to_s)
      @deleted[key.to_s] = "1"
      held
    end

    def key?(key)
      to_h.key?(key.to_s) && !deleted?(key)
    end

    def has_key?(key)
      key?(key)
    end

    def fetch(key, default = nil)
      key?(key) ? raw(key) : default
    end

    # Whether the pending write is a removal, which the response sends expired (`Max-Age=0`), not a cookie whose
    # value is "" (`cookies[:k] = ""`).
    def deleted?(key)
      @deleted.key?(key.to_s)
    end

    # An `expires:` an options Hash gave a write (Devise's remember cookie, `remember_for` out), as the HTTP date
    # Rack writes.
    def record_expires(key, at)
      k = key.to_s
      @flag_expires[k] = at.utc.strftime("%a, %d %b %Y %H:%M:%S GMT")
      k
    end

    # Pending writes, for the dispatcher's Set-Cookie serialization. NOT
    # `to_h`: the siblings ActionDispatch::Flash and ActionDispatch::Session
    # both spell the whole store `to_h` and the dispatcher-facing subset
    # something intent-named (`to_persisted` / `to_cookie`), and Rails' own
    # CookieJar#to_h yields every cookie. This is only @out, so it takes the
    # intent name and leaves `to_h` free for the merged view `[]` reads.
    # (Nor `to_set`, the name this carried until 2026-07-25: spinel rewrites
    # any zero-arg `x.to_set` to `Set.new(x.to_a)` whenever a Set class is in
    # the program, overriding the user-defined method — matz/spinel#3378.)
    def pending
      @out.clear if @discard
      @out
    end

    # Rails' `NullCookieJar`: what this request writes is never sent.
    def discard_writes
      @discard = true
      self
    end

    # The whole jar as a Hash — inbound overlaid by this request's pending
    # writes, i.e. exactly what `[]` reads, materialized. This is the name
    # `pending` above deliberately left free, and it matches Rails, whose
    # CookieJar#to_h also yields every cookie rather than just the writes.
    # (`@inbound.merge(@out)` rather than an empty-literal accumulator: a
    # bare `{}` seed types its values Untyped — the Hash-side accumulator
    # refinement gap — and `merge` of two Hash[String, String] stays
    # concrete, which the fully-typed runtime gate requires.)
    def to_h
      @inbound.merge(@out)
    end

    # Rails spells the same thing `to_hash` on the jar, and that is the
    # name app code reaches for — campfire's `SessionTestHelper
    # #parsed_cookies` rebuilds a jar from `cookies.to_hash`. An alias,
    # not a second implementation.
    def to_hash
      to_h
    end

    # Iterate the merged view, as Rails' CookieJar does (it is Enumerable
    # over the same whole-jar view). Yielding over the fresh Hash `to_h`
    # builds — rather than over @inbound/@out directly — is load-bearing,
    # not incidental: the shape this exists for is lobsters'
    # `remove_unknown_cookies`, which calls `cookies.delete(key)` from
    # inside the block, and `delete` records a write into @out. Walking a
    # snapshot keeps that allowed, the way `Hash#each` + `delete` on a dup
    # is; iterating a live store would mutate the collection being walked.
    def each
      to_h.each { |k, v| yield k, v }
      self
    end
  end

  # The `cookies.signed` view: same storage, signed on the way out and
  # verified on the way in. Rails' SignedKeyRotatingCookieJar, minus the
  # rotation.
  #
  # A cookie that does not verify reads as "" — indistinguishable from
  # absent, which is what Rails does (it answers nil and the app treats
  # the request as signed out). That covers a tampered payload, a bad
  # signature, a value signed for a different cookie name, and a string
  # that is not of the form at all.
  class SignedCookieJar
    # `permanent` is true for `cookies.signed.permanent` and
    # `cookies.permanent.signed`: same signing, writes expire with
    # Rails' twenty years.
    def initialize(jar, permanent = false)
      @jar = jar
      @permanent = permanent
    end

    # NIL for an absent cookie and for anything that does not verify —
    # a tampered payload, a bad signature, a value signed for another
    # name. Rails answers nil for all of those, and it is the one place
    # in this jar where the difference between nil and `""` is visible
    # to an app rather than absorbed by a `.to_s`:
    #
    #   if token = cookies.signed[:session_token]
    #
    # is campfire's `SessionLookup`, and an empty String is TRUTHY in
    # Ruby. Signed out, that branch ran `Session.find_by(token: "")` —
    # correct by accident, one query Rails never makes, and a call site
    # that only checked presence would simply be wrong.
    #
    # The UNSIGNED jar keeps `""`, deliberately: its store is
    # `Hash[String, String]` and a nullable String puts every read on
    # spinel's nullable path. Only this one read is nullable, which is
    # where the truthiness shape actually lives. Ledgered in
    # docs/pipeline/runtime.md.
    # The value as the cookie's JSON gives it back, as Rails' JSON cookie serializer does: a String a String, an Array
    # an Array (Devise's remember cookie, `[[id], salt, at]`), an Integer an Integer.
    def [](key)
      raw = @jar.raw(key)
      return nil if raw == ""
      purpose = "cookie." + key.to_s
      json = ActionController::MessageVerifier.verified_json(
        Rails.application.secret_key_base,
        ActionController::MessageVerifier::SIGNED_COOKIE_SALT,
        raw, purpose, true
      )
      return ActionController::EncryptedCookieJar.parse(json) if json != ""
      json = rotated_json(raw, purpose)
      if json == ""
        # Rails' jar reads again with no purpose: a cookie signed without metadata, by the current secret or an old one.
        json = ActionController::MessageVerifier.verified_unpurposed_json_by_key(
          ActionController::MessageVerifier.derive_key(Rails.application.secret_key_base, ActionController::MessageVerifier::SIGNED_COOKIE_SALT),
          raw, true
        )
        return ActionController::EncryptedCookieJar.parse(json) if json != ""
        json = rotated_json(raw, "")
        return nil if json == ""
      end
      # Rails' `force_reserialize`: a cookie read by an old secret goes back out under the current one.
      @jar.raw_set(key, ActionController::MessageVerifier.envelope(
        Rails.application.secret_key_base,
        ActionController::MessageVerifier::SIGNED_COOKIE_SALT,
        json, purpose, "null", true
      ))
      ActionController::EncryptedCookieJar.parse(json)
    end

    # The message under the first `cookies_rotations.signed` secret that verifies it, by the SHA1 digest those
    # rotations inherit from the jar's; "" when none does. A `purpose` of "" is the jar's read with none.
    def rotated_json(raw, purpose)
      secrets = ActiveSupport::Messages::RotationConfiguration.shared.signed
      i = 0
      while i < secrets.length
        json = if purpose == ""
          ActionController::MessageVerifier.verified_unpurposed_json_by_key(secrets[i], raw, true)
        else
          ActionController::MessageVerifier.verified_json_by_key(secrets[i], raw, purpose, true)
        end
        return json if json != ""
        i += 1
      end
      ""
    end

    # Rails takes either a bare value or an options Hash carrying
    # `value:` beside `httponly:`/`same_site:`/`secure:` — campfire
    # writes the latter.
    def []=(key, value)
      signed = ActionController::MessageVerifier.envelope(
        Rails.application.secret_key_base,
        ActionController::MessageVerifier::SIGNED_COOKIE_SALT,
        ActiveSupport::JSON.encode(ActionController::EncryptedCookieJar.value_of(value)),
        "cookie." + key.to_s, "null", true
      )
      expires = @permanent || (value.is_a?(Hash) && !value[:expires].nil?)
      return value if !expires && @jar.holds?(key, signed)
      @jar.raw_set(key, signed)
      @jar.forget_options(key)
      @jar.record_options(key, value) if value.is_a?(Hash)
      @jar.record_permanent(key) if @permanent
      value
    end

    # `cookies.signed.permanent[:k] = v` — campfire's session cookie.
    def permanent
      ActionController::SignedCookieJar.new(@jar, true)
    end

    def delete(key, options = {})
      @jar.delete(key, options)
    end
  end

  # The `cookies.encrypted` view: same storage, encrypted on the way out
  # and decrypted on the way in. Rails' EncryptedKeyRotatingCookieJar.
  #
  # Unlike the signed view, a read answers the VALUE, not its text: the
  # cookie carries JSON (`cookies_serializer :json`), so a Hash comes back
  # a Hash with String keys and an Integer an Integer. That is what makes
  # this the reader of the session cookie, whose value is the whole
  # session Hash. nil for an absent cookie and for one that does not
  # decrypt for this name, as Rails answers (see MessageEncryptor for
  # what does not).
  class EncryptedCookieJar
    def initialize(jar, permanent = false)
      @jar = jar
      @permanent = permanent
    end

    def [](key)
      raw = @jar.raw(key)
      return nil if raw == ""
      purpose = "cookie." + key.to_s
      json = ActionController::MessageEncryptor.decrypted_json(Rails.application.secret_key_base, raw, purpose)
      return ActionController::EncryptedCookieJar.parse(json) if json != ""
      json = rotated_json(raw, purpose)
      return nil if json == ""
      # Rails' `force_reserialize`, as the signed view's: re-encrypted under the current secret, with no expiry.
      @jar.raw_set(key, ActionController::MessageEncryptor.encrypt(Rails.application.secret_key_base, json, purpose, "null"))
      ActionController::EncryptedCookieJar.parse(json)
    end

    # The message under the first `cookies_rotations.encrypted` secret that decrypts it; "" when none does.
    def rotated_json(raw, purpose)
      secrets = ActiveSupport::Messages::RotationConfiguration.shared.encrypted
      i = 0
      while i < secrets.length
        json = ActionController::MessageEncryptor.decrypted_json_by_key(secrets[i], raw, purpose)
        return json if json != ""
        i += 1
      end
      ""
    end

    # A bare value or Rails' options Hash, as the signed view takes them.
    # The value is written as ActiveSupport's JSON; a permanent write puts
    # its twenty years inside the envelope too, where Rails' jar records
    # `expires` as metadata.
    def []=(key, value)
      exp = "null"
      exp = "\"" + ActionController::MessageVerifier.iso8601_ms(ActionController::EncryptedCookieJar.permanent_time) + "\"" if @permanent
      encrypted = ActionController::MessageEncryptor.encrypt(
        Rails.application.secret_key_base,
        ActiveSupport::JSON.encode(ActionController::EncryptedCookieJar.value_of(value)),
        "cookie." + key.to_s, exp
      )
      @jar.raw_set(key, encrypted)
      @jar.forget_options(key)
      @jar.record_options(key, value) if value.is_a?(Hash)
      @jar.record_permanent(key) if @permanent
      value
    end

    def permanent
      ActionController::EncryptedCookieJar.new(@jar, true)
    end

    def delete(key, options = {})
      @jar.delete(key, options)
    end

    # The value out of either write form, untouched: unlike the signed
    # view's, it is not made a String, because JSON keeps its type.
    def self.value_of(value)
      return value[:value] if value.is_a?(Hash)
      value
    end

    # The JSON text a cookie decrypted to, as a value; nil when it does
    # not parse, which is what Rails answers for a cookie whose message
    # is not JSON (a Marshal-serialized one, say).
    def self.parse(json)
      ActiveSupport::JSON.decode(json)
    rescue StandardError
      nil
    end

    # The instant a permanent write expires at: twenty calendar years
    # out, the moment `CookieJar.permanent_expires` formats for the header.
    def self.permanent_time
      n = Time.now.utc
      Time.utc(n.year + 20, n.month, n.day, n.hour, n.min, n.sec)
    end
  end

  # The `cookies.permanent` view: the unsigned jar's reads and writes,
  # with each write recorded as expiring in twenty years. Rails'
  # PermanentCookieJar, which is also where `cookies.permanent.signed`
  # starts.
  class PermanentCookieJar
    def initialize(jar)
      @jar = jar
    end

    def [](key)
      @jar.raw(key)
    end

    def []=(key, value)
      stored = @jar.raw_set(key, value)
      @jar.record_permanent(key)
      stored
    end

    def signed
      ActionController::SignedCookieJar.new(@jar, true)
    end

    def encrypted
      ActionController::EncryptedCookieJar.new(@jar, true)
    end

    def delete(key, options = {})
      @jar.delete(key, options)
    end
  end

  class Base
    # Lazily initialised so a read before the dispatcher assigns the real jar
    # (e.g. a unit-constructed controller) still returns a usable empty
    # CookieJar rather than nil — mirrors base.rb's eager `@session`, but from
    # a reopen so the CookieJar type stays off the strict targets.
    def cookies
      @cookies = ActionController::CookieJar.new if @cookies.nil?
      @cookies
    end

    def cookies=(value)
      @cookies = value
      value
    end
  end
end

# Rails' `request.cookie_jar`: the env's one jar (`action_dispatch.cookies`), built from the request's Cookie header
# when a gem reaches it first (a Warden strategy a route constraint runs, before any controller), and the
# controller's `cookies` too, so what either writes is what the response sets.
module ActionDispatch
  class Request
    def cookie_jar
      found = @env["action_dispatch.cookies"]
      return found if found.is_a?(ActionController::CookieJar)
      jar = ActionController::CookieJar.new(ActionController::CookieJar.parse_header(@env["HTTP_COOKIE"].to_s))
      jar.for_host(raw_host_with_port)
      @env["action_dispatch.cookies"] = jar
      jar
    end

    def cookie_jar=(jar)
      @env["action_dispatch.cookies"] = jar
      jar
    end

    # The dispatcher's jar for the controller, unless the env holds one already: the one a gem wrote to above it.
    def adopt_cookie_jar(jar)
      found = @env["action_dispatch.cookies"]
      return found if found.is_a?(ActionController::CookieJar)
      jar.for_host(raw_host_with_port)
      @env["action_dispatch.cookies"] = jar
      jar
    end
  end
end

# Rails puts the jar at `ActionDispatch::Cookies::CookieJar` and reaches
# it from a controller as `cookies`; this runtime named the class for the
# layer that owns the accessor instead. Both names are Rails API — app
# code that only ever writes `cookies` never sees the difference, but
# code that rebuilds a jar around a request does:
#
#   ActionDispatch::Cookies::CookieJar.build(request, cookies.to_hash)
#
# is how campfire's SessionTestHelper re-reads a response's signed
# cookies. So the ActionDispatch spelling exists as a constructor onto
# the one implementation above, not as a second jar.
#
# `request` is accepted and ignored. Rails threads it through for the key
# generator and the host-scoping of `domain: :all`; neither is modeled
# here (the verifier keys straight off `Rails.application.secret_key_base`),
# and dropping the parameter would break the documented call shape.
module ActionDispatch
  module Cookies
    class CookieJar
      def self.build(request, cookies)
        ActionController::CookieJar.new(cookies)
      end

      # `CookieJar.new(request)` (actionpack's cookies.rb `initialize(request)`):
      # an empty jar for the request, as a test builds one to hand a
      # service. The request is ignored here, as in `build`.
      def self.new(request = nil, inbound = {})
        ActionController::CookieJar.new(inbound)
      end
    end
  end
end
