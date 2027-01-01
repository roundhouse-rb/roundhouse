# frozen_string_literal: true
# Boot chain — every `require_relative` the app needs, in the order it
# needs them, and NOTHING that starts anything.
#
# Split out of main.rb so `test/test_helper.rb` can share it. The two
# cannot share main.rb itself: the spinel-AOT main.rb boots the server
# UNCONDITIONALLY (its own comment explains why the
# `__FILE__ == $PROGRAM_NAME` guard cannot work under AOT — `__FILE__`
# is "main.rb" and `$PROGRAM_NAME` is the binary's argv[0]), so a test
# that required it opened `storage/development.sqlite3` and died with
# `sqlite3_open(...) failed (14)` before running an assertion.
#
# ONE owner for the order. The harness previously kept its own
# hand-maintained subset of this list; by the time anyone noticed it was
# 23 files short, and the symptom read as a modeling gap
# (`uninitialized constant ActionText`) rather than as a missing require.
#
require "stringio"
# `Time.parse`/`Time#iso8601` — backs the datetime-column accessor
# coercion the Ruby emitter synthesizes (`apply_datetime_lowering`).
require "time"
# `CGI.escape`/`CGI.parse`/`CGI.unescape_html` — app code (lobsters
# models/extras) reaches stdlib CGI directly; Rails gets it via
# ActiveSupport, the CRuby tree gets it here.
require "cgi"
# stdlib ERB for app code that escapes explicitly (`ERB::Util.html_escape`
# in lobsters' Hat#to_html_label) — the util module, not the templating.
require "erb"
# stdlib BigDecimal for app code doing exact decimal math (lobsters'
# Comment#calculated_confidence — its own comment says the Float
# version accumulates enough error to go out of range, so a Float
# shim is not a substitute). The spinel tree gets the same library as
# its bundled `packages/bigdecimal`, required per file by the BUNDLED
# table in src/project.rs.
require "bigdecimal"
# Not required here: few apps reach either, and together they are a tenth of the boot.
Gem.autoload :Package, "rubygems/package"
# stdlib Bundler (without `bundler/setup`, so `$LOAD_PATH` and Gemfile state are
# untouched): app code that spawns external tools (e.g. git hooks) calls
# `Bundler.unbundled_env` / `Bundler.with_unbundled_env` directly.
autoload :Bundler, "bundler"

require_relative "runtime/sqlite_adapter"
# Db primitive surface — backs the lowerer-emitted `_adapter_*`
# methods (Level-3 emit + Phase 1 Arel inline-SELECT expansions).
# Required before active_record so Base.rb's default `_adapter_*`
# helpers and per-model overrides find `Db` at constant-resolution
# time. See project_arel_compile_time_first.md.
require_relative "runtime/db"
# Base64 + JSON + Importmap shims. All required before any framework
# Ruby file that references them so spinel-AOT's static resolver
# sees the constants. The per-app config/importmap.rb (when emitted)
# reopens Importmap with the source-derived pins/entry; Base64 and
# JSON have no per-app override. Under CRuby these shims override
# the stdlib equivalents with semantically-identical implementations
# for the surface framework Ruby actually uses.
require_relative "runtime/base64"
require_relative "runtime/securerandom_active_support"
# stdlib Shellwords, including String#shellescape. The Spinel port is
# runtime/shellwords_spinel.rb and must not be named shellwords.rb:
# runtime/ is on $LOAD_PATH, so the library's own name would answer a
# bare require and hide the method Nokogiri calls.
require "shellwords"
require_relative "runtime/json_impl"
# JsonBuilder — the JSON encoding primitives the Jbuilder lowerer
# emits calls to (`Views::Articles.article_json` etc.). Separate from
# `runtime/json.rb`'s `JSON.generate` shim: this module exposes
# `JsonBuilder.encode_value` / `encode_string` for per-value encoding.
require_relative "runtime/json_builder"
# Params — see the spinel scaffold's main.rb for the rationale. Both
# entry points need it: the CRuby target uses this overlay, and patching
# only the spinel one leaves `<Resource>Params.from_raw` reaching an
# undefined constant on every request that carries params.
# Mime - `Params.wrap` asks the registry whether a request body is JSON
# (Rails' own synonyms and parameters included).
require_relative "runtime/mime"
require_relative "runtime/params"
# Before any gem: rack-attack asks for it while it loads (runtime/action_dispatch_journey.rb).
require_relative "runtime/action_dispatch_journey"
# ActionText::Content — see the spinel scaffold's main.rb. Both entry
# points need it: a `has_rich_text` model's `body` reader constructs
# one on every read, so an unloaded constant is a NameError on the
# first message render, not a lazy failure.
require_relative "runtime/action_text"
require_relative "runtime/importmap"
require_relative "runtime/rails"
# Not part of runtime/rails: the instrumented Notifications paths keep per-thread state the strict targets' typing gate does not follow.
require_relative "runtime/active_support_instrumentation"
# `ActiveSupport::Cache::MemoryStore` (a `Rails::Cache`) and
# `ActiveSupport::Cache.expand_cache_key`.
require_relative "runtime/active_support_cache"
# `GlobalID::Locator` — the READ side of the gid `runtime/rails.rb` mints
# one line up. A channel authorizing a subscribe turns the stream name
# back into a record through it; the two halves live apart because only
# the mint prices every target (see the file's own header).
require_relative "runtime/global_id_locator"
# Park RAILS_ENV where the typed runtime can read it (`Rails.env`
# defaults to development when unset — pass RAILS_ENV=production for
# serving/bench postures; lobsters gates dev-only filters on it).
Rails.env_name = ENV["RAILS_ENV"]
# The key every signed message derives from (signed cookies, signed ids).
# Read here rather than in the framework runtime for the same reason
# RAILS_ENV is: the runtime typing gate doesn't model `ENV[]`.
# Unset, it is generated once and kept in storage/ (runtime/local_secret.rb):
# never the empty string, which anyone could sign with.
require_relative "runtime/local_secret"
Rails.secret_key_base = LocalSecret.resolve(ENV["SECRET_KEY_BASE"])
# Real in-mem cache store behind Rails.cache (CRuby-only; the shared
# runtime's Cache is a recompute-every-fetch no-op).
require_relative "runtime/rails_cache"
require_relative "runtime/rails_application_routes"
require_relative "runtime/gem_middleware"
require_relative "runtime/active_support_duration"
require_relative "runtime/active_support_time_parsing"
require_relative "runtime/active_support_core_ext"
# type_toolkit's `not_nil!` (Kernel / NilClass reopen, CRuby overlay only).
require_relative "runtime/type_toolkit"
# `config_for`'s answer: a Hash subclass with `method_missing`, so it cannot
# live in the shared runtime that reads it (CRuby overlay only).
require_relative "runtime/active_support_ordered_options"
require_relative "runtime/active_support_gzip"
# Blank-predicate helper for receivers `src/lower/blank.rs` had no static
# type to ground on. CRuby could serve those sites through the core_ext
# reopen above; it now takes the same lowered call every other
# ruby-family target does, so the two stay one behaviour.
require_relative "runtime/active_support_ext"
# ActiveSupport's methods on a receiver the lowering left alone, over the functions just loaded.
require_relative "runtime/active_support_core_ext_cruby"
require_relative "runtime/active_support_calendar"
require_relative "runtime/active_model_validator"
require_relative "runtime/active_model_name"
# ActiveSupport::JSON.encode straight through the C generator when the
# value is already JSON-native; the shared walk otherwise.
require_relative "runtime/active_support_json_cruby"
require_relative "runtime/action_view_number_helper"
require_relative "runtime/active_support_number_helper_i18n_cruby"
require_relative "runtime/action_view_form_builder_extras"
# A builder the form lowering does not expand (an app's subclass, a gem's) runs at request time.
require_relative "runtime/action_view_form_builder"
require_relative "runtime/action_view_tags"
require_relative "runtime/active_record"
require_relative "runtime/active_record_attribute_keys"
require_relative "runtime/turbo_broadcastable"
require_relative "runtime/active_record_bang"
require_relative "runtime/active_record_runtime_macros"
# `ActiveRecord::Base.connection_db_config`, `connection_pool` and
# `transaction_open?` over the Db shim loaded above.
require_relative "runtime/active_record_db_config"
require_relative "runtime/active_record_db_config_cruby"
require_relative "runtime/active_record_serialization"
require_relative "runtime/active_record_relation_ext"
require_relative "runtime/arel_predicates"
require_relative "config/schema"
require_relative "config/migrations"
require_relative "runtime/action_dispatch"
# A path or capture with nothing to decode copied in one step.
require_relative "runtime/router_decode_cruby"
require_relative "runtime/action_controller"
# Pagy 43 CRuby/JRuby parity for arbitrary-precision String/Float parsing and
# `:countless` `limit + 1` (guarded so non-pagy and pagy 9 apps stay untouched).
require_relative "runtime/pagy_cruby"
# A URL's host found with String#index, not a substring per position.
require_relative "runtime/substring_search_cruby"
# Replace the portable character walk only after loading the shared policy.
require_relative "runtime/header_validation_cruby"
# Header lookups without a downcased copy, the CSP header joined once.
require_relative "runtime/response_headers_cruby"
# Default headers in one pass; each header name downcased for Rack once per name.
require_relative "runtime/response_header_names_cruby"
# Signed cookies verified once per value per thread, not per request.
require_relative "runtime/message_verifier_cruby"
require_relative "runtime/active_support_message_verifier_cruby"
# Not beside runtime/global_id_locator: `GlobalID::Verifier` is a subclass of the verifier above.
require_relative "runtime/global_id_cruby"
# A fresh request id written as one String (after runtime/action_dispatch, which defines RequestId).
require_relative "runtime/request_id_cruby"
# `allow_browser`'s verdict once per User-Agent per thread, not per request.
require_relative "runtime/browser_blocker_cruby"
# `Hash#to_query`'s nested bracket grammar — a reopen of the shared
# ViewHelpers' scalar `to_query_value`, so AFTER action_controller's
# require chain has defined the shared one; the spinel boot's twin line.
require_relative "runtime/hash_to_query"
# `redirect_back_or_to` — a reopen of ActionController::Base reading the
# parked request; ruby-family only (see the file).
require_relative "runtime/redirect_back"
# The options of `cookies[:k] = { … }` and the Set-Cookie lines; ruby-family only (see the file).
require_relative "runtime/cookie_attributes"
# The real forgery check behind the shared `verify_authenticity_token`
# — a reopen of ActionController::Base, ruby-family only (see the file).
require_relative "runtime/request_forgery_protection"
# Rails' HTTP Token and Basic auth helpers — another reopen of
# ActionController::Base, ruby-family only (see the file).
require_relative "runtime/http_authentication"
# Rails' encrypted session cookie, and the flash inside it: what the two
# dispatchers restore and persist the session through (see the file).
require_relative "runtime/cookie_store"
# The mocha slot `lower::mocha` prepends to an app method a test stubs
# (`User#reset_remote_connections`): the guard is in the APP's code, so it
# runs in production too, where it asks the registry, finds nothing and
# falls through to the real body. It used to be required by the test
# helper alone, and every production call reached an undefined constant
# — destroying a membership (its after_destroy_commit resets the user's
# connections) 500'd on both lanes. Found by once-campfire-rust's model
# scenario (scripts/campfire-db-differential).
require_relative "runtime/mocha_stub"
# An Array attribute value — Rails' space-joined form and the `class:`
# conditional list — a reopen of the shared scalar `attr_value_text`,
# for the same reason and at the same point as the line above.
require_relative "runtime/attr_value_text"
# `Rails.application.executor.wrap` — a DB lease for work on a thread the
# framework did not start (campfire's web-push invalidation handler).
# After rails and db, which it reopens and calls. The other boot requires
# the same file.
require_relative "runtime/rails_executor"
# Active Storage: the shared rows/variants contract, then the ruby
# family's bytes half (disk service, attachable coercion, the engine's
# three routes) reopening it. After action_controller — the disk file
# reopens `ActionView::ViewHelpers.polymorphic_url`, which that require
# chain defines. `multipart` first: `Blob.from_attachable` narrows to
# the `UploadedFile` it defines.
require_relative "runtime/multipart"
# MIME registry — `ActiveStorage.content_type_for_filename` looks up
# extensions through `Mime::Type` when `attach` omits `content_type:`.
require_relative "runtime/mime"
require_relative "runtime/active_storage"
require_relative "runtime/active_storage_disk"
# Column list, metadata reads, IO/instrumented upload, and Enumerable parity.
# Loaded after active_storage_disk so Service#upload extends DiskService's 2-arg form.
require_relative "runtime/active_storage_cruby"
# The video previewer over ffmpeg — see the file.
require_relative "runtime/active_storage_previewer"
# After action_controller: its require chain loads the shared
# action_view/view_helpers, and the safe-buffer overrides must win
# that reopen (same ordering contract as action_controller_session's
# form_authenticity_token override below). url_for rides the same
# contract: the shared view_helpers now defines the typed
# String-identity case, and this overlay's polymorphic is_a? version
# must redefine it for CRuby's residual dynamic sites.
require_relative "runtime/action_view_safe_buffer"
# Set lookup, one regexp scan and appends for the attribute helpers.
require_relative "runtime/action_view_helpers_cruby"
# Text and media helpers no shared runtime answers (`cycle`, `excerpt`, `simple_format`).
require_relative "runtime/action_view_text_helpers_cruby"
# A control's id in one `tr` (the shared sanitize_to_id walks the name).
require_relative "runtime/action_view_sanitize_to_id_cruby"
# `sanitize` / `strip_tags` / `auto_link` on the REAL rails-html-sanitizer
# (guarded — an app that never sanitizes boots without the gem, and the
# shared runtime's scanner stands). AFTER the safe buffer: these return
# SafeString, which that file's `html_escape` is the reader of.
require_relative "runtime/action_view_sanitize"
require_relative "runtime/action_view_url_for"
# `ActionView::RecordIdentifier.dom_id` — Rails' own home for `dom_id`,
# which an app's test helper can name directly. Overlay-only: the
# targets with no module system flatten it onto `ViewHelpers` and
# collide with the delegate.
require_relative "runtime/action_view_record_identifier"
require_relative "runtime/action_view_missing_template"
require_relative "runtime/action_dispatch_request"
# Request header names mapped to Rack env keys once per name.
require_relative "runtime/header_names_cruby"
# Rack::Static hands a plain path it cannot serve to the app without cleaning it.
require_relative "runtime/rack_static_cruby"
require_relative "runtime/action_controller_session"
require_relative "runtime/action_controller_json_render"
require_relative "runtime/action_controller_json_render_cruby"
require_relative "runtime/typed_store"
# has_json (ActiveModel::SchematizedJson) virtual-attribute seam — the
# JSON sibling of the line above. After runtime/json_builder, whose
# string escaper it uses.
require_relative "runtime/schematized_json"
require_relative "runtime/json_column"
require_relative "runtime/action_mailer"
# App-code gem dependencies, guarded so apps that don't use them (the
# blog) boot without the gems installed. The list itself lives in
# runtime/gem_facades.rb — on a ruby-family tree that file IS the
# guarded-require block (project.rs rewrites the spinel façades away),
# and it is also the anchor every emitted class that names a gem
# constant already requires. This line used to be a second copy of the
# list, and the copy had drifted: it was missing rqrcode and
# sentry-ruby, so a gem declared in the Gemfile still went unloaded at
# server boot unless some model happened to pull the anchor in.
require_relative "runtime/gem_facades"
require_relative "runtime/broadcasts"
# Before `thread_state`: it replaces the queue methods with locked,
# per-thread versions, and a later load puts the unlocked ones back.
# An app with no jobs has no `ActiveJob::Base` subclass to load this
# file, and `test/test_helper.rb` calls `ActiveJob` at load time.
require_relative "runtime/active_job"
# ActiveJob payload codecs: after the module and its DeserializationError,
# and after global_id_locator, whose URI parser the record reader uses.
require_relative "runtime/active_job_serialization"
require_relative "runtime/active_job_enqueue"
# A job argument's String in one pass (the shared writer walks its bytes).
require_relative "runtime/active_job_arguments_cruby"
# Sidekiq pushes for an app on queue_adapter :sidekiq: the Redis
# connection (a raising façade unless the tree is on :sidekiq), then the
# envelope and the after-commit hold. Before job_registry, whose COMMIT
# and ROLLBACK edges flush and drop the held pushes.
require_relative "runtime/sidekiq_redis"
require_relative "runtime/sidekiq_push"
# The app's payload jobs (generated), and the drain's payload arm.
require_relative "runtime/job_registry"
# The `sidekiq` role: envelope reads and dead records, then the worker
# (a façade unless the tree is on :sidekiq).
require_relative "runtime/sidekiq_envelope"
require_relative "runtime/sidekiq_worker"
# Broadcasts between processes through Redis, for config/cable.yml's
# `adapter: redis` (a façade unless the tree is on :sidekiq).
require_relative "runtime/redis_cable"
# Broadcasts between processes through SQLite, for config/cable.yml's
# `adapter: solid_cable` (a façade unless the tree names one).
require_relative "runtime/solid_cable"
# Per-request state per THREAD -- reopens Current, the view slots, the
# broadcast log, the job queue and the store memo (see the file).
require_relative "runtime/thread_state"
# A drain thread per serving process, registered by config.ru. After
# thread_state: it wraps that file's locked queue methods.
require_relative "runtime/active_job_cruby"
# Returning view wrappers call ViewBufferCap.alloc/store (see
# lower::view_buffer_passing). Overlay: thread-variable memo +
# String.new(capacity:) from the last render of that page/action.
require_relative "runtime/view_buffer_cap"
# `Turbo::StreamsChannel` — the channel a `<turbo-cable-stream-source>`
# names, AND the `broadcast_*_to` class methods a model's after_commit
# reaches (and an app's own tests mock). One constant, both halves, the
# way turbo-rails ships it. After action_cable, whose `Channel::Base` it
# subclasses, and after broadcasts, whose `record` it calls.
require_relative "runtime/action_cable"
require_relative "runtime/turbo_streams"
require_relative "runtime/turbo_streams_cruby"
require_relative "runtime/cgi_io"
# The Cookie header parsed once per distinct header per thread, a
# permanent cookie's Expires formatted once per second.
require_relative "runtime/cookie_round_trip_cruby"
require_relative "runtime/turbo_action_helper"
require_relative "runtime/turbo_drive_helper"
# Per-app Importmap override (generated by Roundhouse from the source
# app's config/importmap.rb). Conditional because source apps without
# an importmap don't have this file emitted; the runtime/importmap.rb
# fallback stands in that case. The `begin/rescue` is CRuby-style
# error handling — spinel's static analyzer ignores the rescue path,
# which is fine here because Importmap is already defined by the
# fallback require above.
#
# Before config/routes, as in the spinel boot: anything routes reaches
# that computes a constant from `Importmap.pins` must see the reopen
# (rubys/roundhouse#1477).
begin
  require_relative "config/importmap"
rescue LoadError
end
require_relative "config/routes"
# Per-app Rails::Application reopen (generated from the source app's
# config/application.rb) — real config methods (`read_only?`, `name`)
# reached via `Rails.application`. Conditional like the importmap:
# source apps without one fall back to the empty runtime shim class.
begin
  require_relative "config/application"
rescue LoadError
end
# The image processor behind variants: a comment-only stub unless the
# app declares `attachable.variant …`, in which case project.rs swaps
# in the ruby-vips reopen.
#
# AFTER config/application, AND THAT IS THE WHOLE POINT — the swapped-in
# file ends with the app's libvips LOADER POLICY (`Vips.block_untrusted
# (true)` and the `Vips.block("<op>", true)` list from
# config/initializers/vips.rb, lifted onto the Application reopen), so
# it reads `Rails.application.vips_block_untrusted` AT LOAD. Required
# before that reopen it read the framework default `false` and applied
# NOTHING: an emitted campfire decoded every exotic format its own
# initializer blocks, with `Rails.application.vips_block_untrusted`
# answering true the whole time.
#
# This file used to require it forty lines above with a comment saying
# "After config/application", which is why campfire's own
# `vips_loader_policy_test` read as a test-process artifact for as long
# as it did — the comment was believed and the order was not measured.
# The spinel scaffold's boot.rb had it right; only this one was wrong.
require_relative "runtime/active_storage_processor"
# The app's config.time_zone becomes the runtime's default zone (ingest
# synthesizes `config_time_zone` from the one config-DSL line the
# render layer must honor; absent → "UTC", Rails' default). Rails
# presents every AR temporal value in this zone REGARDLESS of the
# host's zone - parse_db_time hydrates UTC then `ActiveSupport.present`
# lands it here, so strftime/iso8601/pubDate offsets match Rails on any
# host - and leaves the process zone alone, so `Time.now` stays the
# host's local time, as in Rails.
tz_name = if Rails.application.respond_to?(:config_time_zone)
  Rails.application.config_time_zone
else
  "UTC"
end
ActiveSupport.set_default_zone(tz_name)
# Rails' fragment caching through the controller: reopens
# `ActionView::ViewHelpers.fragment_read/_write`, so after every file that
# defines them.
require_relative "runtime/action_controller_fragment_caching"
require_relative "runtime/public_files"
require_relative "runtime/public_exceptions"
require_relative "runtime/jbuilder"
require_relative "runtime/action_controller_page_caching"
require_relative "runtime/action_controller_freshness"
require_relative "runtime/solid_queue"
require_relative "runtime/solid_queue_standin"
require_relative "runtime/solid_queue_runner"
if defined?(ActiveJob::SolidQueueRetryState) && defined?(ActiveJob::Base) && ActiveJob::Base.respond_to?(:execute)
  ActiveJob::Base.singleton_class.prepend(ActiveJob::SolidQueueRetryState) unless ActiveJob::Base.singleton_class.ancestors.include?(ActiveJob::SolidQueueRetryState)
end
JobRegistry.singleton_class.prepend(ActiveJob::UnplannedJobs) if defined?(JobRegistry) && (defined?(SolidQueueStore) || defined?(SolidQueueRunner))
require_relative "runtime/integration_session_cruby"
# Rails 8.1.4's full ActionController::Head options hash is a Ruby-family
# feature; strict non-Ruby targets keep the bounded shared implementation.
require_relative "runtime/action_controller_head"
require_relative "runtime/action_dispatch_request_reads"
# `Controller.action(name)`, which a gem's middleware calls (Warden's failure app).
require_relative "runtime/action_controller_endpoint"
require_relative "runtime/action_controller_render"
require_relative "runtime/action_controller_render_cruby"
require_relative "runtime/action_controller_turbo_stream_cruby"
# Rails' FlashHash keeps any key; the shared Flash keeps notice/alert, which every target can type.
require_relative "runtime/flash_any_key"
require_relative "runtime/active_record_migration_cruby"
require_relative "runtime/route_helpers_routes"
# Rails 8.1.4 `send_data(filename:)`: the Content-Disposition escaping
# works over UTF-8 bytes, so it is a Ruby-family reopen as well.
require_relative "runtime/action_controller_send_data"
# Rails puts `lib/` on `$LOAD_PATH` so initializers (`require "rails_ext/..."`)
# resolve carried `lib/` files alongside compiled models. Append rather than
# unshift so stdlib and bundled gems keep precedence.
__rh_lib_dir = File.expand_path("lib", __dir__)
$LOAD_PATH.push(__rh_lib_dir) if File.directory?(__rh_lib_dir) && !$LOAD_PATH.include?(__rh_lib_dir)

# Rails 8 defaults `ActiveSupport::Logger.new(io)` to `SimpleFormatter`
# (plain `"#{msg}\n"` without Ruby `::Logger::Formatter`'s timestamp header),
# while still honoring custom `logger.formatter = ...`. Loaded after gems so
# stdlib `logger` does not trigger duplicate-constant warnings, and before
# `app/models` so subsequent `require_relative "../runtime/logger"` is a no-op.
begin
  prev_verbose = $VERBOSE
  $VERBOSE = nil
  # Load Ruby's stdlib `Logger` first so `::Logger.new(io)` carries its real
  # constructor and level methods before `runtime/logger.rb` reopens `::Logger`
  # and defines `ActiveSupport::Logger`.
  require "logger"
  require_relative "runtime/logger"
rescue LoadError
ensure
  $VERBOSE = prev_verbose
end
if defined?(ActiveSupport::Logger)
  module ActiveSupport
    class Logger
      SEVERITY_NAMES = %w[debug info warn error fatal unknown].freeze
      SEVERITY_MAP = {
        "DEBUG" => ::Logger::DEBUG,
        "INFO" => ::Logger::INFO,
        "WARN" => ::Logger::WARN,
        "ERROR" => ::Logger::ERROR,
        "FATAL" => ::Logger::FATAL,
        "UNKNOWN" => ::Logger::UNKNOWN
      }.freeze

      unless const_defined?(:SimpleFormatter, false)
        class SimpleFormatter < ::Logger::Formatter
          def call(_severity, _timestamp, _progname, msg)
            "#{String === msg ? msg : msg.inspect}\n"
          end
        end
      end

      unless const_defined?(:NullSink, false)
        class NullSink
          def <<(_str)
            self
          end

          def write(str)
            str.to_s.bytesize
          end

          def close
            nil
          end
        end
        class RotatingFileSink
          def initialize(path, shift_age, shift_size)
            @path = path
            @shift_age = shift_age
            @shift_size = shift_size || 1_048_576
            @mutex = Mutex.new
            @closed = false
            @io = open_file
          end

          def <<(str)
            data = str.to_s
            @mutex.synchronize do
              return self if @closed
              @io = open_file if @io.nil? || @io.closed?
              rotate_if_needed(data.bytesize)
              @io << data
            end
            self
          end

          def write(str)
            data = str.to_s
            @mutex.synchronize do
              return 0 if @closed
              @io = open_file if @io.nil? || @io.closed?
              rotate_if_needed(data.bytesize)
              @io.write(data)
            end
          end

          def close
            @mutex.synchronize do
              @closed = true
              @io.close unless @io.nil? || @io.closed?
            end
          end

          private

          def open_file
            f = File.open(@path, "a")
            f.sync = true
            f
          end

          def rotate_if_needed(incoming_bytes)
            if @shift_age.is_a?(Integer) && @shift_age > 0
              return if @io.size + incoming_bytes <= @shift_size
              @io.close unless @io.closed?
              begin
                if @shift_age == 1
                  File.truncate(@path, 0) if File.exist?(@path)
                else
                  (@shift_age - 3).downto(0) do |i|
                    src = "#{@path}.#{i}"
                    File.rename(src, "#{@path}.#{i + 1}") if File.exist?(src)
                  end
                  File.rename(@path, "#{@path}.0") if File.exist?(@path)
                end
              ensure
                @io = open_file
              end
            elsif @shift_age.is_a?(String) || @shift_age.is_a?(Symbol)
              prev = period_key(@io.mtime)
              curr = period_key(Time.now)
              return if prev.nil? || prev == curr
              @io.close unless @io.closed?
              begin
                File.rename(@path, "#{@path}.#{prev}") if File.exist?(@path)
              ensure
                @io = open_file
              end
            end
          end

          def period_key(t)
            case @shift_age.to_s
            when "daily" then t.strftime("%Y%m%d")
            when "weekly" then (Date.new(t.year, t.month, t.day) - t.wday).strftime("%Y%m%d")
            when "monthly" then t.strftime("%Y%m")
            end
          end
        end
      end

      alias_method :_rh_orig_initialize, :initialize unless method_defined?(:_rh_orig_initialize)
      alias_method :_rh_orig_write_entry, :write_entry unless method_defined?(:_rh_orig_write_entry)

      def initialize(logdev = nil, shift_age = 0, shift_size = 1_048_576, level: ::Logger::DEBUG, progname: "", formatter: nil, **_rest)
        io = if logdev.nil?
          NullSink.new
        elsif logdev.is_a?(String)
          if shift_age.nil? || shift_age == 0
            f = File.open(logdev, "a")
            f.sync = true
            f
          else
            RotatingFileSink.new(logdev, shift_age, shift_size)
          end
        else
          logdev
        end
        _rh_orig_initialize(io)
        @formatter = formatter || SimpleFormatter.new
        @progname = progname.nil? ? "" : progname.to_s
        self.level = level
      end

      def _rh_local_level_key
        @__rh_local_level_key ||= :"__rh_as_logger_local_level_#{object_id}"
      end

      def _rh_coerce_level(value)
        return value if value.is_a?(Integer)
        idx = SEVERITY_NAMES.index(value.to_s.downcase)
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
        local_level || (@level ||= ::Logger::DEBUG)
      end

      def level=(value)
        @level = _rh_coerce_level(value)
      end

      def debug?
        level <= ::Logger::DEBUG
      end

      def info?
        level <= ::Logger::INFO
      end

      def warn?
        level <= ::Logger::WARN
      end

      def error?
        level <= ::Logger::ERROR
      end

      def fatal?
        level <= ::Logger::FATAL
      end

      def silence(temporary_level = ::Logger::ERROR)
        previous = local_level
        self.local_level = temporary_level
        yield self
      ensure
        Thread.current[_rh_local_level_key] = previous
      end

      def write_entry(severity, message)
        sev = SEVERITY_MAP[severity.to_s] || ::Logger::DEBUG
        return nil if sev < level
        _rh_orig_write_entry(severity, message)
      end

      unless method_defined?(:close)
        def close
          @io.close if @io.respond_to?(:close)
          nil
        end
      end

      def debug(message = nil, &block)
        return nil unless debug?
        write_entry("DEBUG", message.nil? && block ? block.call : message)
      end

      def info(message = nil, &block)
        return nil unless info?
        write_entry("INFO", message.nil? && block ? block.call : message)
      end

      def warn(message = nil, &block)
        return nil unless warn?
        write_entry("WARN", message.nil? && block ? block.call : message)
      end

      def error(message = nil, &block)
        return nil unless error?
        write_entry("ERROR", message.nil? && block ? block.call : message)
      end

      def fatal(message = nil, &block)
        return nil unless fatal?
        write_entry("FATAL", message.nil? && block ? block.call : message)
      end
    end

    if const_defined?(:TaggedLogging, false)
      class TaggedLogging
        def level
          @logger.respond_to?(:level) ? @logger.level : ::Logger::DEBUG
        end

        def level=(value)
          @logger.level = value if @logger.respond_to?(:level=)
        end

        def silence(temporary_level = ::Logger::ERROR, &block)
          if @logger.respond_to?(:silence)
            @logger.silence(temporary_level) { block ? block.call(self) : nil }
          else
            block ? block.call(self) : nil
          end
        end
      end
    end
  end
end
# The app/models.rb aggregator (generated — see apply_models_aggregator)
# loads every model/support class. Model files only require their own
# LOAD-time deps (superclass, class-body consts); method-body references
# between them count on this line having run before any dispatch.
require_relative "app/models"
require_relative "app/views"
ActionView::ViewDynamicRender.install_on(Views) if defined?(Views)
# In Rails, helper modules included into a view context can dynamically invoke
# route helpers (e.g. `public_send("#{prefix}_memory_#{tab}_path", ...)`),
# render partials/components, call `ActionView::ViewHelpers`, and call
# controller methods / declared `helper_method`s.
rh_helper_routes = Module.new do
  def current_page?(*args, **kwargs, &block)
    ActionView::ViewHelpers.current_page?(*args, **kwargs, &block)
  end

  def t(*args, **kwargs, &block)
    ActionView::ViewHelpers.t(*args, **kwargs, &block)
  end
  alias_method :translate, :t

  def l(*args, **kwargs)
    ActionView::ViewHelpers.l(*args, **kwargs)
  end
  alias_method :localize, :l

  def render(options = nil, locals_arg = nil, **kwargs, &block)
    ctrl = defined?(ActionController::Current) && ActionController::Current.respond_to?(:controller) ? ActionController::Current.controller : nil
    ctx = defined?(ActionView::Base) ? ActionView::Base.new : nil
    if ctx && ctrl
      ctx.controller = ctrl if ctx.respond_to?(:controller=)
      ctrl.instance_variables.each do |ivar|
        next if ivar == :@__rh_controller || ivar == :@_rh_erbout || ivar == :@output_buffer
        next if ctx.instance_variable_defined?(ivar)
        ctx.instance_variable_set(ivar, ctrl.instance_variable_get(ivar))
      end
    end
    ActionView::ViewHelpers.render_view_dynamic(options, locals_arg, controller: ctrl, context: ctx, **kwargs, &block)
  end

  def _rh_controller_helper_allowed?(ctrl, name)
    return false unless ctrl && ctrl.respond_to?(name, true)
    return false unless defined?(ActionController::Base) && ActionController::Base.respond_to?(:rh_controller_helper_methods)
    declarers = ActionController::Base.rh_controller_helper_methods[name.to_s]
    return false unless declarers
    return true if declarers == true
    declarers.any? do |entry|
      if entry.is_a?(String)
        ctrl.class.ancestors.any? { |a| a.name == entry }
      elsif entry.is_a?(Module)
        ctrl.is_a?(entry)
      else
        false
      end
    end
  end

  def method_missing(name, *args, **kwargs, &block)
    if defined?(RouteHelpers)
      if (name.end_with?("_path") || name.end_with?("_url")) && RouteHelpers.respond_to?(name)
        return RouteHelpers.public_send(name, *args, **kwargs, &block)
      elsif name.end_with?("_url")
        path_name = :"#{name[0..-5]}_path"
        if RouteHelpers.respond_to?(path_name)
          defaults = if defined?(Rails) && Rails.respond_to?(:application) &&
              Rails.application.respond_to?(:default_url_options)
            Rails.application.default_url_options || {}
          else
            {}
          end
          host = kwargs[:host] || defaults[:host] || "example.com"
          protocol = kwargs[:protocol] || defaults[:protocol] || "http"
          port = kwargs[:port] || defaults[:port]
          path_kwargs = kwargs.reject { |k, _| k == :host || k == :protocol || k == :port || k == :only_path }
          path = if path_kwargs.empty?
            RouteHelpers.public_send(path_name, *args, &block)
          else
            RouteHelpers.public_send(path_name, *args, **path_kwargs, &block)
          end
          return path if kwargs[:only_path]
          proto = protocol.to_s.sub(%r{://\z}, "")
          origin = port ? "#{proto}://#{host}:#{port}" : "#{proto}://#{host}"
          return "#{origin}#{path}"
        end
      end
    end
    ctrl = defined?(ActionController::Current) && ActionController::Current.respond_to?(:controller) ? ActionController::Current.controller : nil
    if ctrl
      guard = (Thread.current[:__rh_helper_delegate_guard] ||= {})
      guard_key = [object_id, name]
      unless guard[guard_key]
        guard[guard_key] = true
        begin
          rguard = (Thread.current[:__rh_helper_respond_guard] ||= {})
          rkey = [ctrl.object_id, name]
          allowed = false
          unless rguard[rkey]
            rguard[rkey] = true
            begin
              allowed = _rh_controller_helper_allowed?(ctrl, name)
            ensure
              rguard.delete(rkey)
            end
          end
          if allowed
            return kwargs.empty? ? ctrl.send(name, *args, &block) : ctrl.send(name, *args, **kwargs, &block)
          end
        ensure
          guard.delete(guard_key)
        end
      end
    end
    if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(name)
      return kwargs.empty? ? ActionView::ViewHelpers.public_send(name, *args, &block) : ActionView::ViewHelpers.public_send(name, *args, **kwargs, &block)
    end
    if ctrl
      guard = (Thread.current[:__rh_helper_delegate_guard] ||= {})
      guard_key = [object_id, name]
      unless guard[guard_key]
        guard[guard_key] = true
        begin
          helper_methods_map = defined?(ActionController::Base) && ActionController::Base.respond_to?(:rh_controller_helper_methods) ? ActionController::Base.rh_controller_helper_methods : nil
          if !(helper_methods_map && helper_methods_map.key?(name.to_s)) && !Object.method_defined?(name)
            rguard = (Thread.current[:__rh_helper_respond_guard] ||= {})
            rkey = [ctrl.object_id, name]
            ctrl_responds = false
            unless rguard[rkey]
              rguard[rkey] = true
              begin
                ctrl_responds = ctrl.respond_to?(name)
              ensure
                rguard.delete(rkey)
              end
            end
            if ctrl_responds
              return kwargs.empty? ? ctrl.public_send(name, *args, &block) : ctrl.public_send(name, *args, **kwargs, &block)
            end
          end
        ensure
          guard.delete(guard_key)
        end
      end
    end
    super
  end

  def respond_to_missing?(name, include_private = false)
    return super if Thread.current[:__rh_scanning_helper_modules]
    if defined?(RouteHelpers)
      return true if (name.end_with?("_path") || name.end_with?("_url")) && RouteHelpers.respond_to?(name)
      return true if name.end_with?("_url") && RouteHelpers.respond_to?(:"#{name[0..-5]}_path")
    end
    ctrl = defined?(ActionController::Current) && ActionController::Current.respond_to?(:controller) ? ActionController::Current.controller : nil
    if ctrl
      rguard = (Thread.current[:__rh_helper_respond_guard] ||= {})
      rkey = [ctrl.object_id, name]
      unless rguard[rkey]
        rguard[rkey] = true
        begin
          return true if _rh_controller_helper_allowed?(ctrl, name)
        ensure
          rguard.delete(rkey)
        end
      end
    end
    return true if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(name)
    if ctrl
      rguard = (Thread.current[:__rh_helper_respond_guard] ||= {})
      rkey = [ctrl.object_id, name]
      unless rguard[rkey]
        rguard[rkey] = true
        begin
          helper_methods_map = defined?(ActionController::Base) && ActionController::Base.respond_to?(:rh_controller_helper_methods) ? ActionController::Base.rh_controller_helper_methods : nil
          return true if !(helper_methods_map && helper_methods_map.key?(name.to_s)) && ctrl.respond_to?(name) && !Object.method_defined?(name)
        ensure
          rguard.delete(rkey)
        end
      end
    end
    super
  end
end
mod_name = Module.instance_method(:name)
ObjectSpace.each_object(Module) do |mod|
  next if mod.is_a?(Class) || mod.frozen?
  mname = mod_name.bind_call(mod)
  next unless mname && mname.end_with?("Helper") &&
    !mname.start_with?("ActionView::", "ActionController::", "ActiveSupport::", "ActiveRecord::")
  begin
    mod.extend(rh_helper_routes)
  rescue FrozenError
    nil
  end
end

# Rails' `ViewComponent::Base` mixes in standard `ActionView::Helpers` so
# components can call `tag`, `content_tag`, `safe_join`, `link_to`, `concat`,
# `capture` (`super` from `ViewComponent::Base#capture`), etc. directly in
# `#call` and compiled templates. Include a module so ViewComponent's own
# methods take precedence and `super` resolves naturally.
if defined?(::ViewComponent::Base)
  rh_view_component_helpers = Module.new do
    %i[
      tag safe_join raw h link_to button_to sanitize
      image_tag label_tag hidden_field_tag text_field_tag text_area_tag
      select_tag check_box_tag radio_button_tag submit_tag button_tag
    ].each do |helper_name|
      define_method(helper_name) do |*args, **kwargs, &block|
        result = if kwargs.empty?
          ActionView::ViewHelpers.public_send(helper_name, *args, &block)
        else
          ActionView::ViewHelpers.public_send(helper_name, *args, **kwargs, &block)
        end
        if result.is_a?(String) && !result.is_a?(SafeString)
          SafeString.new(result)
        else
          result
        end
      end
    end

    def simple_format(text, html_options = {}, options = {})
      ActionView::ViewHelpers.simple_format_text(text, html_options, options)
    end

    def form_tag(url_for_options = {}, options = {}, **kwargs, &block)
      opts = options.is_a?(Hash) ? options.dup : {}
      opts.merge!(kwargs) unless kwargs.empty?
      result = if block
        ActionView::ViewHelpers.form_tag(url_for_options, opts) { capture(&block) }
      else
        ActionView::ViewHelpers.form_tag(url_for_options, opts)
      end
      result.is_a?(String) && !result.is_a?(SafeString) ? SafeString.new(result) : result
    end

    %i[
      class_names token_list strip_tags truncate pluralize dom_id current_page?
      number_with_delimiter number_to_currency number_to_percentage
      number_to_human number_to_human_size time_ago_in_words
      distance_of_time_in_words l localize
    ].each do |helper_name|
      define_method(helper_name) do |*args, **kwargs, &block|
        if kwargs.empty?
          ActionView::ViewHelpers.public_send(helper_name, *args, &block)
        else
          ActionView::ViewHelpers.public_send(helper_name, *args, **kwargs, &block)
        end
      end
    end

    def content_tag(name, content_or_options = nil, options = nil, escape = true, &block)
      if block
        opts = content_or_options.is_a?(Hash) ? content_or_options : {}
        escape_flag = (options == false || escape == false) ? false : true
        if !escape_flag
          prev_buf = @output_buffer
          buf = ActionView::OutputBuffer.new
          @output_buffer = buf
          value = begin
            ActionView::ViewHelpers._rh_with_capture_buffer(buf) { yield }
          ensure
            @output_buffer = prev_buf
          end
          written = buf.to_s
          body = !written.empty? ? written : (value.is_a?(String) ? value : "")
        else
          body = capture(&block)
        end
        SafeString.new(ActionView::ViewHelpers.content_tag_html(name, body.to_s, opts))
      else
        opts = options.is_a?(Hash) ? options : {}
        if !escape || ActionView::ViewHelpers.html_safe_value?(content_or_options)
          SafeString.new(ActionView::ViewHelpers.content_tag_html(name, content_or_options.to_s, opts))
        else
          SafeString.new(ActionView::ViewHelpers.content_tag(name, content_or_options, opts))
        end
      end
    end

    def concat(value)
      buf = respond_to?(:output_buffer) ? output_buffer : nil
      if buf
        buf << value
        buf
      else
        ActionView::ViewHelpers.html_escape(value)
      end
    end

    def capture(*args, &block)
      return "" unless block_given?
      prev_buf = @output_buffer
      buf = ActionView::OutputBuffer.new
      @output_buffer = buf
      value = nil
      begin
        value = ActionView::ViewHelpers._rh_with_capture_buffer(buf) { yield(*args) }
      ensure
        @output_buffer = prev_buf
      end
      written = buf.to_s
      if !written.empty?
        SafeString.new(written)
      elsif value.is_a?(String)
        if value.respond_to?(:html_safe?) && value.html_safe?
          value.is_a?(SafeString) ? value : SafeString.new(value.to_s)
        else
          SafeString.new(ActionView::ViewHelpers.html_escape(value))
        end
      else
        SafeString.new("")
      end
    end
  end
  ::ViewComponent::Base.include(rh_view_component_helpers)
end
if defined?(::ViewComponent::Translatable)
  rh_view_component_translatable = Module.new do
    HTML_SAFE_KEY_RE = /(?:_|\b)html\z/
    RESERVED_I18N_KEYS = %i[
      locale scope default raise throw cascade fallback separator
      deep_interpolation skip_interpolation count exception_handler
    ].freeze

    def translate(key = nil, **options)
      return nil if key.nil?
      key_str = key.to_s
      html_safe_key = key_str.match?(HTML_SAFE_KEY_RE)
      opts = options.dup
      if html_safe_key
        opts.each do |k, v|
          next if RESERVED_I18N_KEYS.include?(k)
          next if v.is_a?(Numeric)
          opts[k] = ActionView::ViewHelpers.h(v)
        end
      end
      res = if key_str.start_with?(".")
        scope_base = if respond_to?(:__vc_i18n_scope)
          __vc_i18n_scope
        elsif self.class.respond_to?(:__vc_i18n_scope)
          self.class.__vc_i18n_scope
        end
        return super if scope_base.nil? || scope_base.to_s.empty?
        opts[:scope] = opts.key?(:scope) ? [*Array(opts[:scope]), scope_base] : scope_base
        ActionView::ViewHelpers.t(key_str.delete_prefix("."), **opts)
      else
        ActionView::ViewHelpers.t(key, **opts)
      end
      if html_safe_key && res.is_a?(String) && !res.html_safe?
        SafeString.new(res)
      elsif html_safe_key && res.is_a?(Array)
        res.map { |el| el.is_a?(String) && !el.html_safe? ? SafeString.new(el) : el }
      else
        res
      end
    end
    alias_method :t, :translate
  end
  ::ViewComponent::Translatable.prepend(rh_view_component_translatable)
  ::ViewComponent::Base.singleton_class.prepend(rh_view_component_translatable) if defined?(::ViewComponent::Base)
end

if defined?(ActionController::Base) && !ActionController::Base.respond_to?(:logger=)
  class ActionController::Base
    def self.logger
      return @logger if instance_variable_defined?(:@logger)
      return superclass.logger if superclass.respond_to?(:logger) && superclass != Object
      defined?(::Rails) && ::Rails.respond_to?(:logger) ? ::Rails.logger : nil
    end

    def self.logger=(value)
      @logger = value
    end

    def logger
      self.class.logger
    end
  end
end

# Rails Active Record Encryption ENV configuration (`ACTIVE_RECORD_ENCRYPTION_*`):
# matches Rails' `config/application.rb` / Railtie mapping so fresh processes
# booted via `bin/rails runner` observe ENV-supplied encryption keys.
if defined?(ActiveRecord::Encryption) && ActiveRecord::Encryption.respond_to?(:config)
  {
    primary_key: "ACTIVE_RECORD_ENCRYPTION_PRIMARY_KEY",
    deterministic_key: "ACTIVE_RECORD_ENCRYPTION_DETERMINISTIC_KEY",
    key_derivation_salt: "ACTIVE_RECORD_ENCRYPTION_KEY_DERIVATION_SALT"
  }.each do |prop, env_key|
    val = ENV[env_key]
    if val && !val.empty?
      ActiveRecord::Encryption.config[prop] = val
    end
  end
end

# CRuby I18n subtree Hash & `default: nil` parity:
# - When a dynamic key resolves to a translation subtree, return the nested
#   Symbol-keyed Hash instead of raising `NotImplementedError`, matching Rails.
# - When an explicit `default: nil` (or a `default:` Array containing `nil`)
#   misses, return `nil` instead of missing-translation markup.
begin
  require_relative "runtime/i18n_locale"
rescue LoadError
end
if defined?(::I18n) && ::I18n.respond_to?(:translate_runtime)
  module RoundhouseCrubyI18nNilDefault
    def translate_runtime(key, options, lazy_scope, in_view, raises)
      if options.is_a?(Hash) && options.key?(:default)
        default_opt = options[:default]
        if default_opt.nil? || (default_opt.is_a?(Array) && default_opt.include?(nil))
          loc = options.key?(:locale) ? locale_name(options[:locale]) : locale.to_s
          scope = scope_text(options[:scope])
          name = key.to_s
          fallback_full = ""
          if name.start_with?(".") && !lazy_scope.empty?
            parts = lazy_scope.split("\u001c", 2)
            primary_scope = parts[0].to_s
            fallback_scope = parts[1].to_s
            fallback_full = normalize_key(scope.empty? ? fallback_scope + name : scope + "." + fallback_scope + name) unless fallback_scope.empty?
            name = primary_scope + name
          end
          full = normalize_key(scope.empty? ? name : scope + "." + name)
          count = options[:count]
          found = runtime_lookup(loc, full, count, fallback_full)
          return super unless found.nil?
          return nil if default_opt.nil?
          default_opt.each do |entry|
            next if entry.nil?
            if entry.is_a?(Symbol)
              k = normalize_key(scope.empty? ? entry.to_s : scope + "." + entry.to_s)
              unless runtime_lookup(loc, k, count).nil?
                return super(key, options.merge(default: entry), lazy_scope, in_view, raises)
              end
            else
              return super(key, options.merge(default: entry), lazy_scope, in_view, raises)
            end
          end
          return nil
        end
      end
      super
    end
  end
  ::I18n.singleton_class.prepend(RoundhouseCrubyI18nNilDefault) unless ::I18n.singleton_class.ancestors.include?(RoundhouseCrubyI18nNilDefault)
end
if defined?(::I18n) && (::I18n.respond_to?(:subtree_translation) || ::I18n.respond_to?(:translate_runtime))
  module RoundhouseCrubyI18nSubtree
    def _rh_cruby_i18n_catalog
      return @__rh_cruby_i18n_catalog if @__rh_cruby_i18n_catalog
      leaves = {}
      nodes = {}
      order = []
      empties = {}
      chains = {}
      opaque = {}
      sep = "\u001C"
      path = File.join(Rails.root.to_s, "config", "i18n_translations")
      text = File.exist?(path) ? File.read(path) : ""
      text.split("\u001E").each do |line|
        fields = line.split("\u001F")
        kind = fields[0].to_s
        if kind == "L" || kind == "M"
          if kind == "L"
            leaves[fields[1]] = fields[2].to_s
          else
            empties[fields[1]] = true
            nodes[fields[1]] = true
          end
          order << fields[1].to_s
          parts = fields[1].split(".")
          j = parts.length - 1
          while j > 1
            nodes[(parts[0, j] || []).join(".")] = true
            j -= 1
          end
        elsif kind == "O"
          opaque[fields[1]] = true
          parts = fields[1].split(".")
          j = parts.length - 1
          while j > 1
            nodes[(parts[0, j] || []).join(".")] = true
            j -= 1
          end
        elsif kind == "F"
          chains["#{fields[1]}#{sep}#{fields[2]}"] = fields[3].to_s.split(",")
        end
      end
      @__rh_cruby_i18n_catalog = { leaves: leaves, nodes: nodes, order: order, empties: empties, chains: chains, opaque: opaque }
    end

    def _rh_cruby_symbolize_i18n(val)
      case val
      when Hash
        val.each_with_object({}) { |(k, v), acc| acc[k.is_a?(String) ? k.to_sym : k] = _rh_cruby_symbolize_i18n(v) }
      when Array
        val.map { |item| _rh_cruby_symbolize_i18n(item) }
      else
        val
      end
    end

    def _rh_cruby_deep_merge_i18n(target, source)
      return target unless source.is_a?(Hash)
      source.each do |k, v|
        if target[k].is_a?(Hash) && v.is_a?(Hash)
          _rh_cruby_deep_merge_i18n(target[k], v)
        else
          target[k] = v
        end
      end
      target
    end

    def _rh_cruby_deep_dup_i18n(val)
      case val
      when Hash
        val.each_with_object({}) { |(k, v), acc| acc[k] = _rh_cruby_deep_dup_i18n(v) }
      when Array
        val.map { |item| _rh_cruby_deep_dup_i18n(item) }
      when String
        val.dup
      else
        val
      end
    end

    def _rh_cruby_merge_yaml_file(store, file)
      begin
        parsed = YAML.safe_load(File.read(file), aliases: true, permitted_classes: [Symbol, Date, Time])
      rescue StandardError
        parsed = nil
      end
      return unless parsed.is_a?(Hash)
      _rh_cruby_deep_merge_i18n(store, _rh_cruby_symbolize_i18n(parsed))
    end

    def _rh_cruby_i18n_yaml_store
      return @__rh_cruby_i18n_yaml_store if @__rh_cruby_i18n_yaml_store
      require "yaml" unless defined?(YAML)
      # Seed bundled Rails non-String defaults (`src/i18n/rails/activesupport.en.yml`)
      # so structured lookups like `I18n.t("date")` retain bundled arrays/booleans/ints
      # even when Rails gems are not installed in the target Ruby environment.
      store = {
        en: {
          date: {
            day_names: %w[Sunday Monday Tuesday Wednesday Thursday Friday Saturday],
            abbr_day_names: %w[Sun Mon Tue Wed Thu Fri Sat],
            month_names: [nil, "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"],
            abbr_month_names: [nil, "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
            order: %w[year month day],
          },
          number: {
            format: { precision: 3, significant: false, strip_insignificant_zeros: false },
            currency: { format: { precision: 2, significant: false, strip_insignificant_zeros: false } },
            human: { format: { precision: 3, significant: true, strip_insignificant_zeros: true } },
          },
        },
      }
      # Mirror `src/i18n/mod.rs` load order: bundled Rails locales -> gem locales -> app locales.
      if defined?(Gem::Specification)
        [
          ["activesupport", "lib/active_support/locale/en.yml"],
          ["activemodel", "lib/active_model/locale/en.yml"],
          ["activerecord", "lib/active_record/locale/en.yml"],
          ["actionview", "lib/action_view/locale/en.yml"],
        ].each do |gem_name, rel_path|
          begin
            spec = Gem::Specification.find_by_name(gem_name)
            file = File.join(spec.full_gem_path, rel_path)
            _rh_cruby_merge_yaml_file(store, file) if File.file?(file)
          rescue StandardError, LoadError
            nil
          end
        end
      end
      root_str = Rails.root.to_s
      source_gems_dir = File.join(root_str, ".roundhouse", "source_gems")
      if Dir.exist?(source_gems_dir)
        Dir.glob(File.join(source_gems_dir, "*", "config", "locales", "**", "*.{yml,yaml}")).sort.each do |file|
          _rh_cruby_merge_yaml_file(store, file)
        end
      end
      locales_dir = File.join(root_str, "config", "locales")
      if Dir.exist?(locales_dir)
        Dir.glob(File.join(locales_dir, "**", "*.{yml,yaml}")).sort.each do |file|
          _rh_cruby_merge_yaml_file(store, file)
        end
      end
      @__rh_cruby_i18n_yaml_store = store
    end

    def _rh_cruby_yaml_lookup(loc, full)
      node = _rh_cruby_i18n_yaml_store[loc.to_sym]
      return [false, nil] unless node.is_a?(Hash)
      full.split(".").each do |seg|
        return [false, nil] unless node.is_a?(Hash)
        sym = seg.to_sym
        return [false, nil] unless node.key?(sym)
        node = node[sym]
      end
      [true, _rh_cruby_deep_dup_i18n(node)]
    end

    I18N_RESERVED_OPTIONS = %i[
      locale scope default raise throw cascade fallback separator
      deep_interpolation skip_interpolation fallback_in_progress
      fallback_original_locale format object resolve count exception_handler
    ].freeze

    def _rh_cruby_interpolate_structured(val, options, html = false)
      return val unless options.is_a?(Hash) && !options[:skip_interpolation] &&
                        options.keys.any? { |k| !I18N_RESERVED_OPTIONS.include?(k) }
      case val
      when String
        respond_to?(:interpolate_runtime) ? interpolate_runtime(val, options, html) : val
      when Array
        val.map { |item| _rh_cruby_interpolate_structured(item, options, html) }
      when Hash
        if options[:deep_interpolation]
          val.each_with_object({}) { |(k, v), acc| acc[k] = _rh_cruby_interpolate_structured(v, options, false) }
        else
          val
        end
      else
        val
      end
    end

    def _rh_cruby_fallback_chain(cat, loc)
      sep = "\u001C"
      env = Rails.env.to_s
      cat[:chains]["#{loc}#{sep}#{env}"] || cat[:chains]["#{loc}#{sep}"] || [loc]
    end

    def _rh_cruby_candidates(key, scope, lazy_scope)
      raw_name = key.to_s
      candidates = []
      if raw_name.start_with?(".") && !lazy_scope.empty?
        parts = lazy_scope.split("\u001c", 2)
        primary_scope = parts[0].to_s
        fallback_scope = parts[1].to_s
        candidates << (scope.empty? ? "#{primary_scope}#{raw_name}" : "#{scope}.#{primary_scope}#{raw_name}")
        candidates << (scope.empty? ? "#{fallback_scope}#{raw_name}" : "#{scope}.#{fallback_scope}#{raw_name}") unless fallback_scope.empty?
      else
        candidates << (scope.empty? ? raw_name : "#{scope}.#{raw_name}")
      end
      candidates.map { |raw| raw.split(".").reject(&:empty?).join(".") }
    end

    def _rh_cruby_subtree_hash(full_or_candidates, loc, include_opaque: false, chain: nil)
      candidates = full_or_candidates.is_a?(Array) ? full_or_candidates : [full_or_candidates]
      candidates = candidates.reject { |c| c.nil? || c.empty? }
      return nil if candidates.empty?
      cat = _rh_cruby_i18n_catalog
      leaves = cat[:leaves]
      nodes = cat[:nodes]
      opaque = cat[:opaque]
      chain ||= _rh_cruby_fallback_chain(cat, loc)
      first = nil
      matched_full = nil
      chain.each do |l|
        candidates.each do |cand|
          at_cand = "#{l}.#{cand}"
          if leaves.key?(at_cand) || opaque.key?(at_cand) || nodes.key?(at_cand)
            first = l
            matched_full = cand
            break
          end
        end
        break if first
      end
      return nil unless first
      at = "#{first}.#{matched_full}"
      return nil if leaves.key?(at)
      has_opaque = opaque.key?(at) || opaque.keys.any? { |k| k.start_with?("#{at}.") }
      if has_opaque && !nodes.key?(at)
        return nil unless include_opaque
        found, val = _rh_cruby_yaml_lookup(first, matched_full)
        return val if found && !val.nil?
        return nil
      end
      return nil unless nodes.key?(at)
      prefix = "#{at}."
      empties = cat[:empties]
      tree = {}
      cat[:order].each do |k|
        next unless k.start_with?(prefix)
        parts = k[prefix.length..].split(".")
        node = tree
        if empties.key?(k)
          parts.each do |seg|
            sym = seg.to_sym
            node[sym] = {} unless node[sym].is_a?(Hash)
            node = node[sym]
          end
        else
          parts[0...-1].each do |seg|
            sym = seg.to_sym
            node[sym] = {} unless node[sym].is_a?(Hash)
            node = node[sym]
          end
          node[parts[-1].to_sym] = leaves[k].to_s
        end
      end
      if has_opaque
        found, val = _rh_cruby_yaml_lookup(first, matched_full)
        if found && val.is_a?(Hash)
          _rh_cruby_deep_merge_i18n(tree, val)
        end
      end
      tree
    end

    def subtree_translation(key)
      loc = if respond_to?(:locale)
        locale.to_s
      elsif defined?(::I18nHost) && ::I18nHost.respond_to?(:locale_name) && !::I18nHost.locale_name.empty?
        ::I18nHost.locale_name
      elsif respond_to?(:app_default_locale)
        app_default_locale.to_s
      else
        "en"
      end
      tree = _rh_cruby_subtree_hash(key.to_s, loc, include_opaque: true)
      return tree unless tree.nil?
      super
    end

    def _rh_cruby_mark_html_array_items(val)
      case val
      when String
        (defined?(SafeString) && !(val.respond_to?(:html_safe?) && val.html_safe?)) ? SafeString.new(val) : val
      when Array
        val.map { |item| _rh_cruby_mark_html_array_items(item) }
      else
        val
      end
    end

    def _rh_cruby_resolve_structured(key, options, lazy_scope, in_view = false)
      return nil unless options.is_a?(Hash) && options[:count].nil?
      loc = if options.key?(:locale) && respond_to?(:locale_name)
        locale_name(options[:locale])
      elsif options.key?(:locale) && !options[:locale].nil?
        options[:locale].to_s
      elsif respond_to?(:locale)
        locale.to_s
      elsif respond_to?(:app_default_locale)
        app_default_locale.to_s
      else
        "en"
      end
      scope = respond_to?(:scope_text) ? scope_text(options[:scope]) : options[:scope].to_s
      normalized = _rh_cruby_candidates(key, scope, lazy_scope)
      raw_defaults = if !in_view && options.key?(:default)
        defs = options[:default].is_a?(Array) ? options[:default] : [options[:default]]
        defs.take_while { |d| d.is_a?(Symbol) }
      else
        []
      end
      val = nil
      if in_view || raw_defaults.empty?
        val = _rh_cruby_subtree_hash(normalized, loc, include_opaque: true)
      else
        cat = _rh_cruby_i18n_catalog
        full_chain = _rh_cruby_fallback_chain(cat, loc)
        primary_loc = full_chain.first || loc
        return nil if normalized.any? { |cand| cat[:leaves].key?("#{primary_loc}.#{cand}") }
        val = _rh_cruby_subtree_hash(normalized, loc, include_opaque: true, chain: [primary_loc])
        if val.nil?
          raw_defaults.each do |sym|
            def_cands = _rh_cruby_candidates(sym, scope, lazy_scope)
            full_chain.each do |l|
              def_cands.each do |cand|
                at = "#{l}.#{cand}"
                if cat[:leaves].key?(at)
                  leaf = cat[:leaves][at]
                  return leaf if options[:skip_interpolation]
                  return respond_to?(:interpolate_runtime) ? interpolate_runtime(leaf, options, false) : leaf
                end
                if cat[:opaque].key?(at) || cat[:nodes].key?(at)
                  val = _rh_cruby_subtree_hash([cand], loc, include_opaque: true, chain: [l])
                  break unless val.nil?
                end
              end
              break unless val.nil?
            end
            break unless val.nil?
          end
        end
        if val.nil? && full_chain.length > 1
          rest = full_chain[1..]
          val = _rh_cruby_subtree_hash(normalized, loc, include_opaque: true, chain: rest)
        end
      end
      return nil if val.nil?
      html_key = in_view && normalized.any? do |cand|
        respond_to?(:html_safe_key?) ? html_safe_key?(cand) : (cand.end_with?("_html") || cand.end_with?(".html") || cand == "html")
      end
      if html_key && val.is_a?(Array)
        interpolated = _rh_cruby_interpolate_structured(val, options, true)
        _rh_cruby_mark_html_array_items(interpolated)
      else
        _rh_cruby_interpolate_structured(val, options, false)
      end
    end

    def translate_runtime(key, options, lazy_scope, in_view, raises)
      val = _rh_cruby_resolve_structured(key, options, lazy_scope, in_view)
      return val unless val.nil?
      super
    end

    def translate_any(key, options, lazy_scope, in_view, raises)
      val = _rh_cruby_resolve_structured(key, options, lazy_scope, in_view)
      return val unless val.nil?
      res = super
      if in_view && res.is_a?(String) && !(res.respond_to?(:html_safe?) && res.html_safe?)
        defined?(SafeString) ? SafeString.new(res) : res
      else
        res
      end
    end
  end
  ::I18n.singleton_class.prepend(RoundhouseCrubyI18nSubtree) unless ::I18n.singleton_class.ancestors.include?(RoundhouseCrubyI18nSubtree)
end
