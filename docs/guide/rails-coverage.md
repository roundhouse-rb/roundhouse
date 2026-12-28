# Rails coverage

Roundhouse does not implement Rails. It recognizes the Rails an app
uses — the conventions, the DSL, the helpers — and lowers each
recognized form to target-neutral IR that every emitter consumes. So
"is X supported?" has two parts: does the analyzer recognize X, and
does each target have a lowering and a runtime for it. This page is
the feature-level answer as of this snapshot; the per-app answer is
the tools:

- `roundhouse check --continue` ([`check.md`](check.md)) — the survey
  report lists every construct the analyzer did not recognize in
  *your* app, and the gem census lists every gem it does not model.
- the MCP `wont_lower` tool ([`mcp.md`](mcp.md)) — for a named target,
  the constructs in your app that have no lowering to it.

Those are authoritative and current; this page is the map.

## Two tiers

Coverage is proven by apps, not by feature lists. Two apps define the
tiers.

**The blog** (`fixtures/real-blog`, the Rails 8 scaffold with articles,
comments, nested routes, validations, Turbo Streams, Action Cable,
Tailwind, JSON endpoints) is the shared DOM-equivalence fixture for
**every server target** in scheduled full validation. Ordinary PRs run the
Ruby floor plus selected target lanes; pushes to canonical `main` run Ruby
plus Spinel. The extra-language matrix waits for the three-hour schedule or
`ci:full`. See [CI coverage](../ci/README.md).
A passing target's comparison proves the blog's features on that target.

**Campfire** (Basecamp's chat product — file attachments with image
variants, rich text, web push, bots and webhooks, full-text search,
signed and encrypted cookies and sessions, `Current`, fragment caching, rate
limiting, ~70 routes) is what the **Ruby shape** — running on CRuby,
and compiled by [Spinel](spinel.md) — passes the same gate against,
along with Campfire's own test suite and its cable broadcasts. What
Campfire uses beyond the blog is supported on those two lanes, and
reaches the others as their emitters and runtimes catch up.

## Structural pattern matching

Ruby 3 `case/in`, predicate matches (`value in pattern`) and required
matches (`value => pattern`) are ingested separately from `case/when`.
The Ruby-family emitter preserves native patterns, guards, pins, captures,
array/find/hash destructuring and rest bindings, including bare `**` and
`**nil`. CRuby emit-and-run tests cover dispatch, escaping bindings,
partial bindings after failed guards, and mismatch exceptions; expression
tests also check syntax round-trips and once-only pin evaluation.

Other language targets reject these constructs before emitting a project,
including apparently simple literal/nil/binding patterns. Their existing
`case/when` renderers do not consistently preserve Ruby `===`, bindings,
or `NoMatchingPatternError`; no portable subset is claimed yet. The
Ruby-shaped Spinel output uses native syntax, not a separately implemented
matching runtime. Compile/runtime support still depends on the pinned
Spinel compiler. Deconstructed element types remain gradual where the
analyzer cannot determine the protocol's result shape.

## Local method visibility

Model and library/concern ingest preserve statically known `public`,
`protected`, and `private` on local definitions, including singleton
blocks and inline `private def` forms. Named changes must follow an
unambiguous local definition; forward references, inherited-only names,
dynamic names/conditional declarations, and visibility-sensitive
redefinitions remain unsupported. Concern class-method carriers have
their own lexical scope, distinct from the concern's own singletons.
`private_class_method`/`public_class_method` inside singleton blocks or
concern class-method carriers address a further singleton level and
remain unsupported, rather than changing the flattened methods.

The retained singleton form of `module_function` is public even when
the source instance method is private; `extend self` instead retains
the source visibility. Bare instance-visibility markers end the
`module_function` mode but not `extend self`. This does not add the
separate private instance copy or copy/redefinition semantics to the
existing one-method-per-name lowering.
`module_function` inside singleton blocks or concern class-method
carriers remains unsupported: its public copy belongs to the carrier,
not the includer, so it must not make the includer's method public.

The common Ruby/Spinel emitter writes named visibility immediately after
each definition, not sticky sections. A plain `private` does not affect
`def self.x`; constructors remain implicitly private unless explicitly
made public. CRuby emit-and-run tests prove wrapper calls, `send`,
`public_send`, and `respond_to?(name, include_private)` for model, library,
and concern methods. This is not a strict-target visibility/reflective
dispatch compatibility claim, nor a Spinel runtime verification.
Nonpublic model accessor macros that have not become local `MethodDef`s
are still diagnosed rather than silently emitted as public. Existing
model lowering's synthesized-name precedence is unchanged.

Thin builder-yielding form wrappers retain owner-local `data:` computations
through generated callable bridges when the expression is frame-independent
and defaults are literal. The bridge has required typed parameters, while
the original private helper methods remain private. Model/URL/namespace and
id/class syntax is not hidden behind bridges; executable defaults, captures
and shared wrapper-local frames are outside this correction. CRuby regression
tests cover helper-name shadowing, private dispatch and single evaluation;
this is not a general wrapper-inlining or compiled Spinel compatibility claim.

### Static concern method macros

Concern-provided class methods such as Writebook's `positioned_within`
can specialize parameterless `define_method` blocks into ordinary model
methods before inference. Required positional and required/optional
keyword arguments must bind immutable Symbols. Named visibility applies
only to methods defined in that invocation. Each includer gets its own
bindings; the supplying include must precede the call.

This is not general metaprogramming support. Ambiguous providers,
repeated/nested invocations, synthesized/inherited method collisions,
overridden macro primitives, mutable captures, splats/destructuring,
block parameters, constant references with unproven lexical binding,
control flow, and effects outside definitions remain unsupported.
Recognized but unrepresentable macros fail strict ingestion; survey mode
records the gap and retains the original model body without partial expansion.
Literal reflection is grounded only on public generated association/scope
APIs without app-owned dispatcher/target/reader overrides. The shared
Ruby/Spinel emission path then threads these calls through Relations.

CRuby emit-and-run tests prove the parent binding, filtering, ordering,
self-exclusion and reflective privacy of the generated helpers, not the
whole Positionable concern (locking/rebalancing/callbacks), strict-target
execution or compiled Writebook compatibility. Writebook remains a
diagnostic corpus until its independent framework and Spinel gaps close.

## Argument forwarding

A packet (`...`, an anonymous `*`, `**` or `&`, and `**options`) names none of
its arguments, so passing it on is right only where the method it reaches
kept the parameters it was written with. These shapes are supported on
`ruby` and `jruby`, where Ruby binds the packet itself:

| Destination | Example |
|---|---|
| A method the program defines, found from the receiver's class. Its declaration is checked | `target(...)`, `Sink.build(...)`, `super(...)` |
| The same when a class is reopened, or only a subclass or an includer defines the method | `around_row(...)` calling `row_template(...)` |
| A receiver whose class is not known | `@object.public_send(*, **)`, `view_context.tag(...)` |
| `new` of a class of Ruby's own, or of a plain class of the program | `Array.new(...)`, `def self.call(...) = new(...).call` |
| A method every object has | `public_send(name, ...)`, `respond_to?(...)` |
| A method Ruby's own String, Symbol, Integer, Float, Array or Hash has, on a value of that type | `name.sub(...)` |
| Whatever the class's own `method_missing` takes | `def method_missing(name, ...)` |
| `super(**options)` with nothing of Rails above the class | `class Failed < StandardError` |

Still an error, on every target:

- a method Rails answers: `link_to(...)`, `render(...)`, `Article.where(...)`,
  `Article.new(...)` with no `initialize` of its own, `"text".truncate(...)`;
- `try(...)`, and any call on `errors` (`record.errors.add(...)`);
- a class method other than `new` of a class of Ruby's own (`Time.at(...)`), and
  of a class outside the program;
- `new(...)` inside a `Data.define` class;
- a call on `self` inside a `has_many` extension block;
- a method that takes an anonymous `&`, `**nil`, or a destructured parameter
  beside `...`.

An explicit argument list in place of the packet avoids each.

`spinel` takes the same shapes except a `super` that leaves the program and a
call on a class of Ruby's own or a value of one (`Array.new(...)`,
`Enumerator.new(...)`, `"abc".sub(...)`), which it refuses. Those beyond a declaration the program holds have been run on
CRuby only. The strict targets refuse every method that declares `...` or
`**`; `check`, which is about no one target, does not report that.

## Active Record

| | Blog tier (all targets) | Campfire tier (ruby, spinel) |
|---|---|---|
| Attributes | From `db/schema.rb` (migrations as fallback), typed per column; `id`, timestamps, defaults, nullability | + `enum`, `serialize` columns (`coder: JSON`; `coder: YAML`/`Psych`, loaded safely with Symbols permitted; `type: Array` or `type: Hash` over either, NULL read as the empty value and another class raising `SerializationTypeMismatch`; a `where` value of the coder's class (any value under a plain YAML coder) compared as one serialized value, not an `IN` list or another table's conditions, and kept as the attribute of a record built from that `where`; a coder class of the app's with its own `self.load`/`self.dump`; a value the YAML coder's safe dump refuses (a `Time`) is refused at save, as `Psych::DisallowedClass` on CRuby and `NotImplementedError` on Spinel, whose psych checks only Symbols; not `default:` over a YAML or typed one, any other `type:`, a bare `YAML`/`Psych`/`Array`/`Hash` the model shadows with a constant of its own, or the strict targets), `has_json` columns, `attribute :column, :type` over a table column of another type (`:string`, `:integer`, `:float`, `:decimal` or `:boolean` over a string, text, integer, float, decimal or boolean column, which every model of the table declares: the declared type replaces the column's for reads, writes and conditions; Ruby, JRuby and Spinel on SQLite, not a key, an enum or `:string` over a decimal), `attribute :column, default:` over a table column of its own type, not a date or time one (a Boolean, Integer, Float or String literal of the column's type, or a zero-arity lambda of literals, constants and the class's own public class methods, run with the class as `self`, which is how an Array or Hash default is written: a new record that names no value starts at it, one read back keeps its row), `store_accessor` over a `json`/`jsonb`, `hstore` or `store …, coder: JSON` column (reader and writer per key; not the per-key dirty methods), `hstore` columns (a Hash of Strings, read, written and compared as Rails does; Ruby, JRuby and Spinel, not an array of them), `has_secure_token`, `has_secure_password` (real bcrypt); `alias_attribute` of a column (reader, writer and predicate, and the alias, by Symbol or String, in a condition (a nested one's too), order, pluck, calculation, attribute read, `update_all`/`update_counters` or insert/upsert row, counter name, association scope or `uniqueness:` rule; not its dirty methods, nor an insert's or upsert's `unique_by:`/`update_only:`/`returning:`) |

| Associations | `belongs_to`, `has_many` (with `dependent:`), `has_one`; association readers, builders, `<assoc>_ids` | + `has_many :through`, polymorphic, `touch:`, `has_one_attached`/`has_many_attached`, `has_rich_text` |
| Validations | `presence` (a NOT NULL integer column with no default reads nil until it is assigned, as in Rails; on a NOT NULL float, decimal or reference column with no default, or one the model writes through its own `<col>=`, it is a reported gap on every target), `absence`, `length` (min/max), `numericality` (bounds, `only_integer`), `format`, `inclusion` (an enum's `Model.statuses.keys` or labels included; on a NOT NULL column with no default, a listed label stored as 0 is a reported gap, as is a list with only some of the labels that store one value), `uniqueness` (`scope:`, `case_sensitive:`, `allow_nil:`/`allow_blank:`; a strict target probes each rule with one `SELECT 1 … LIMIT 1`, and one over a temporal, JSON, enum, array or polymorphic column is a reported gap there); `errors`, `full_messages`, `valid?` | + custom `validate` methods, conditional `if:`/`unless:`, `confirmation` (`case_sensitive:`; the `<attr>_confirmation` accessor where the model has none), and each `validates_<kind>_of` form as the `validates` call Rails makes of it (`validates_comparison_of`'s `comparison:` rule is a reported gap) |
| Callbacks | `after_create_commit` and the Turbo `broadcasts_to` family | + `broadcasts_to` a record's stream (`broadcasts_to :entry`, `->(note) { note.entry }`), `before_save`/`after_save`, `before_destroy`, `after_touch`, STI-aware callback inheritance |
| Queries | `where` (hash and string), `order`, `limit`, `find`, `find_by`, `first`/`last`, `count`, `exists?`, `includes`, `pluck`, named `scope`s — folded to SQL by the Arel builder | + `joins`, `left_joins`, `group` with `count`, `sum`, `minimum` and `maximum` (a grouped `average`, and a `sum`, `minimum` or `maximum` keyed by an enum column, is a reported gap), `select`, `distinct`, `or`, `none`, `find_or_create_by`, `insert_all`, `update_all`, `in_batches`, `sum`; a live `Relation` for chains the builder can't fold |
| Persistence | `create`, `save`, `update`, `destroy`, `new`/`build` | + `destroy!`, `increment!`, `update_columns`, transactions, dirty tracking predicates |
| STI | — | `type` column dispatch, subclass scopes, `is_a?` on records; a subclass's own `validates`, bare-symbol callbacks and `attribute :column, default:` over the base table (a class-body declaration nothing models is reported) |

**Concern blocks.** A Concern's `included do` runs on the class that
includes it, at its `include`, in Ruby's order: `include A, B` runs B's
block first, and a Concern that the Concern itself includes runs before
it. On a model the statements are read as the model's own body would
be, `class << self`, accessors, `define_method` loops and an
`alias_method` of the block's own `def` included. On a plain class
they are read as that class's body. A statement the includer is not
given is an error that names it. A keyword `alias` in a model's
Concern still stops ingest. A controller is given its Concerns'
filters, delegates and aliases, and any other block statement is still
a warning there. On Spinel, a `cattr_accessor` or `mattr_accessor` with
no `default:` is refused, in a class body or a Concern's block.

### SQL identifier boundary

Compiler-generated SQLite DDL, indexes, seeds and Arel/model CRUD quote
physical identifiers without renaming them, including keywords, spaces,
hyphens and embedded quotes. Emitted models keep `table_name` raw and
provide the SQL spelling separately to `Relation`; ordinary filter/order
chains on those models use it too. A dot in one physical name stays part
of that name, not a new schema-qualified ingest feature. Quoting metadata
does not widen the Ruby table-name declarations ingest can interpret.

This is not complete quoting of every SQL path. Association JOIN strings,
nested dynamic qualifiers/column names and native adapter fallbacks remain
gaps: accepted source can still generate invalid SQL there, without a new
unsupported diagnostic. The compiler SQL dialect is SQLite, not
PostgreSQL/MySQL. `tests/sql_identifiers.rs` executes synthetic SQLite and
emitted CRuby cases; its other language checks prove DDL string preservation,
including literal interpolation markers, not whole-project execution on
every target. Native hand-written models still need SQL-ready identifiers;
the Base metadata fallback does not dynamically quote arbitrary names.

The runtime typing ledger records one additional unresolved self-send in
the isolated RBS probe and three additional gradual reads for raw
`RecordNotFound` messages through Relation's existing untyped model handle.
The strict fully-typed runtime gate and diagnostics are unchanged; this does
not add generic class-object/Relation support to strict targets.

## Action Controller

| | Blog tier | Campfire tier |
|---|---|---|
| Actions | The seven RESTful actions and any other; implicit render | + Rails 8.1.4 `head(status, options = nil)` on Ruby + Spinel (see below), `send_file`, `rescue_from`, `rate_limit` (`to:`/`within:`/`by:`/`with:`/`only:`/`except:`, counted in the app's cache as in Rails), `invisible_captcha` (`only:`/`except:`/`prepend:` → honeypot `spam?` on `subtitle` only; rotated/custom names unmodeled), pretender `impersonates :scope` when the controller defines a local `current_<scope>` (wraps it as `true_<scope>`, adds `impersonate_` / `stop_impersonating_`; inherited-only Devise helpers stay unsupported) |
| Filters | `before_action` with `only:`/`except:`, ivar flow into views | + `around_action`, `after_action`, `if:`/`unless:` guards (symbol and lambda), `skip_before_action`, filters from concerns |
| Params | `params.expect`, `params.require(...).permit(...)`, `params[:id]`; typed by the schema they're assigned to | + nested permits, arrays, `params.merge`, indifferent access; a missing resource answers 400; JSON bodies wrapped under the model name (`wrap_parameters`, on by default since `load_defaults 7.0`); multiparameter keys (`title(1)`, `body(2i)`) on a String or Text attribute, stored as Rails stores them (see below) |
| Responses | `render` (template, partial, `json:`, `status:`), `redirect_to` (record, path, `status:`), `respond_to` with `format.html`/`format.json`, `flash` and `flash.now` | + `expires_in`, `stale?`/`fresh_when` (answered as always fresh — a deliberate divergence), `cookies` and `cookies.signed`/`.permanent`, `session`, `helper_method`, `add_flash_types` (literal Symbols), `layout` |
| Concerns | `include`d modules with `included do` filter blocks | + `class_methods`, concern-defined actions and helpers |
| Auth and request | — | `Current` attributes, `authenticate_by`, signed/global ids, `has_secure_password` sessions; `request.headers` (`[]`, `fetch`, `key?`, case-insensitive HTTP and Rack names), `request.authorization` (including Rack and legacy authorization env keys), route-only `request.path_parameters`, and HTTP Token/Bearer and Basic auth helpers |

**Multiparameter keys.** Rails' `permit(:title)` also keeps `title(1)`,
`title(2i)` and `title(3f)`, the parts `date_select` submits, and
assignment rebuilds the attribute from them. For a String or Text
attribute (and `has_secure_password`'s password, confirmation and
challenge), Rails assigns the text of the parts Hash, so `title(1)=T`
stores `{1 => "T"}`. Roundhouse reproduces that text, Ruby 3.4's
`Hash#inspect` form, for parts that are plain printable ASCII (no `"`,
`\` or `#`) or `i` integers, with a blank part as `nil`. Validations see
it, and a save writes it, as in Rails. Any other attribute type (a date
column builds a Date), an `f` part, other text, or only blank parts raise
an error naming the gap before the record changes. `date_select` itself
is not supported. This is the Ruby family (Ruby and Spinel) only: the
other targets ignore multiparameter keys.

The Spinel dispatcher forwards incoming request headers into the request's
Rack env (`HTTP_*`, plus unprefixed `CONTENT_TYPE` and `CONTENT_LENGTH`).
Token and Bearer schemes are matched case-insensitively. This covers the
request/authentication surface, not application-specific authorization
policy or unsupported route behavior.

`ActionController::Head#head` takes a positional status and optional
options hash. Roundhouse supports registered status symbols, integer
statuses, and `nil` (defaulting to 200); a Hash passed as the status and
unknown status symbols raise. The special symbol keys `:location` and
`:content_type` are removed from the options. Content-type symbols resolve
through Roundhouse's built-in MIME registry (`:json` → `application/json`);
string content types retain their media type with charset removed. Without
an explicit type, negotiated formats also resolve through that registry
(`.xml` → `application/xml`). The registry is fixed; app-specific
`Mime.register` extensions are not supported. Other String/Symbol header
names are normalized and their values stringified. A path-string location
is resolved through `url_for` and stripped of header-injection controls,
while a record in `location:` is lowered through its conventional singular
route helper (`@article` → `article_path(@article.id)`);
custom polymorphic routing, nested record routes, and custom `to_param`
are not implied by this support claim. The response body is empty, and
the runtime omits Content-Type for 1xx, 204, 205 and 304 statuses. Direct
runtime tests cover 100, 199, 204, 205 and 304; emitted Rack and native
HTTP probes verify the wire headers and empty body for 204, 205 and 304.
Calling `head` after a render or redirect raises
`AbstractController::DoubleRenderError`; the initial empty body alone
does not count as a performed response.

These claims are verified for the Ruby output on CRuby and for the Spinel
output by running the emitted app over native HTTP. They do not claim
ActionController::Head parity on the other emit targets. Rails 8.1.4's
implementation returns `true`; that is source behavior, not a return-value
promise in the API prose.

## Action View

| | Blog tier | Campfire tier |
|---|---|---|
| Templates | ERB; partials (`render "form"`, `render @articles`, `render partial:` with locals and collections); layouts; `content_for`/`yield`; locale-specific templates (`show.de.html.erb`), picked by `I18n.locale` with Rails' fallback order | + HAML is read by the analyzer; emit is ERB-only today |
| Helpers | `link_to`, `button_to`, `form_with` and the form builder (`label`, `text_field`, `text_area`, `submit`, `hidden_field`), `dom_id`, `pluralize`, `truncate`, `l`/`t` with the app's locale files, `csrf_meta_tags`/`csrf_meta_tag`, `stylesheet_link_tag`, `javascript_importmap_tags`, `turbo_stream_from`, `cache` | + `image_tag`/`asset_path` with digests, `tag.*` builders, `content_tag`, `sanitize` (safe-list sanitizer port), `turbo_frame_tag`, the rest of the form builder (`select`, `check_box`, `radio_button`, `button`, `url_field`, `email_field`, `number_field`, `range_field`, `search_field`, `telephone_field`/`phone_field`, `password_field`, `file_field`, `rich_text_area`, `fields_for`, `collection_select` with literal methods and options among `include_blank:`/`prompt:`/`selected:` (not `multiple:`), `collection_check_boxes` with literal methods, an `:id` value method and a block that asks its builder only for `check_box`/`label`/`text`/`value`/`object`; any other builder method, and the `in:`/`within:` and `autosave:`/`onsearch:` options Rails rewrites at render, is an error), `hidden_field_tag`, `time_ago_in_words`, `number_to_human`, `url_for` |
| JSON | jbuilder views (`json.extract!`, `json.array!`, partials) | + `as_json`/`to_json` shapes on records and plain objects |
| Turbo | Turbo Streams broadcast on model commit, `turbo_stream` responses, frames | + custom stream targets and `broadcast_*_later`; page refreshes (`turbo_refresh_method_tag`/`turbo_refresh_scroll_tag` with a literal option, and `Turbo::StreamsChannel.broadcast_refresh_to` with streamables known only at run time, named by `Turbo::Streams::StreamName#stream_name_from` as turbo-rails names them, without the `request-id` that lets the originating browser skip its own refresh); `capture_turbo_stream_broadcasts` with or without a block, answering elements whose `["action"]`/`["target"]` read the attributes |

## The rest of the framework

| Component | Status |
|---|---|
| Action Cable | Every server target: `/cable`, `turbo_stream_from` subscriptions, model broadcasts. Campfire tier adds application channels with `subscribed`/`unsubscribed`, `stream_for`, and presence, and client actions (`subscription.perform(action, data)`) with Rails' rules for which methods are actions and which receive `data`. |
| Active Job | Campfire tier: `perform_later` runs on an in-process queue in the app; `ActiveJob::TestHelper` assertions in the tests. On the Ruby-family lanes a job is queued as a serialized ActiveJob payload (GlobalID records, primitives, Symbols, Times and Arrays of them), honoring `queue_as`, `discard_on ActiveJob::DeserializationError` and `enqueue_after_transaction_commit`; a job with other argument types keeps a closure, with a warning. With `queue_adapter :sidekiq` on `ApplicationJob`, those lanes push payload jobs to Redis in Sidekiq 8's format instead, honoring literal `set(wait:, wait_until:, queue:)`; the same build runs them as a Sidekiq worker (`./app sidekiq`, `ruby sidekiq.rb`) reading config/sidekiq.yml, with broadcasts through Redis under config/cable.yml's `adapter: redis`, or a Ruby Sidekiq process can. The worker retries failed jobs with Sidekiq's rules (`retry`, `retry_for`, `dead: false`, `:max_retries:`) and its scheduler moves due retries and scheduled jobs back onto their queues. Literal `retry_on`, `discard_on`, `retry_jitter` and `sidekiq_options` (`retry`, `retry_queue`, `retry_for`, `dead`) are honored as Active Job and Sidekiq honor them. The other targets warn and run jobs in process. Under `queue_adapter :solid_queue` the in-process queue keeps each job's queue (`queue_as`, literal `set(queue:)`), and on the Ruby-family lanes `SolidQueue::Queue.find_by_name(name).clear` drops that queue's waiting jobs; `SolidQueue::Semaphore` is always empty, since `limits_concurrency` is not modeled. On the Ruby-family lanes, under every adapter but `:inline`, `:test` and `:sidekiq` (which writes Redis's `schedule`), a literal `set(wait:)`/`set(wait_until:)` holds the job in process until its time (it does not survive a restart; targets with no queue drain run it at once, with a warning), and `ActiveJob::TestCase` tests run, with `assert_enqueued_with(at:)` matching the held job's time. On those lanes the server also runs Solid Queue's recurring tasks (`config/recurring.yml`, the section for `Rails.env`): `class:` tasks, and `command:` tasks when the app carries Solid Queue's source, on schedules that fire evenly (`every N seconds`/`every N minutes` with N dividing 60, `every hour`, `every hour at minute M`); any other task is ledgered as a warning and not run. No other external queue adapter. |
| Active Storage | Campfire tier: blobs and attachments, the disk service, the engine's routes (redirect and representation), variants via libvips on Spinel. No cloud services. The targets outside the Ruby family refuse the attachment macros and each call of its url helpers (`rails_blob_path`, `rails_direct_uploads_url`, …). |
| Action Text | Campfire tier: `has_rich_text`, the safe-list sanitizer, attachment rendering. |
| Action Mailer | Ruby tier: mailer classes, `mail(...)`, `deliver_now`/`deliver_later` — delivery appends to `ActionMailer::Base.deliveries`, one log every mailer's `deliveries` answers (Rails' `:test` method, which the emitted tests assert against); `default_params` and `_prefixes` as Rails derives them. Interceptors and observers (`register_interceptor`, `register_observer`, `config.action_mailer.interceptors` / `observers`) named by class, and the writers an interceptor changes a mail with; a registration the build cannot read is an error. No SMTP. |
| Routing | `resources`/`resource` (nested, `only:`/`except:`, `member`/`collection`), `namespace`/`scope`, `root`, `get`/`post`/…, `constraints` (on path segments; a request constraint — a lambda, a guard object's `matches?`, or a `host:`/`subdomain:`/`protocol:`/`domain:`/`port:` key — is asked with the request by the CRuby/JRuby/Spinel router, which goes on to the next route when it refuses, and refuses the routes it guards on the other targets, which keep their URL helpers), format suffixes (a `format: "json"` on a route, or on a `scope`/`namespace` for the routes inside that name none, is the forced format and the requirement both), route files `config/application.rb` adds to `config.paths["config/routes.rb"]` (a quoted path, `Rails.root.join(…)`, `"#{Rails.root}/…"`, a `Dir[…]` glob of `*`/`**`, or an Array of them, in a statement the class body runs unconditionally; `.unshift` loads ahead of `config/routes.rb`, `.concat`/`<<`/`.push` after it, each file its own `draw`, in `Dir[]`'s order), Active Storage's mounted engine, Devise's `devise_for` (drawn from the installed Devise source, so the model's modules, `controllers:`, `path:`, `path_names:`, `skip:`/`only:` and gem-added modules are Devise's own; OmniAuth callbacks whose providers are not known are left out and reported), `devise_scope` as a path-transparent wrapper, and `with_options` (its options deep-merged into each block-free route call inside, the call's own keys winning; a child with its own block, a block parameter, or two hash values under one key is declined). Not: Devise `authenticate`/`authenticated`/`unauthenticated` route guards (unsupported because Warden constraints are not enforced; strict ingest fails, while survey mode records a gap and omits their route blocks), `concern`, `direct` (a custom URL helper with an arbitrary body — dropped), `mount` of any other engine, Doorkeeper's DSL. |
| Configuration | `config.x.*`, initializers that define constants or mix modules into models (an in-tree engine's initializers define top-level constants too), `Rails.application.config` reads, the app's inflections. An autoloaded file that holds only constants (`LegacyName = CurrentName`) defines them on the CRuby, JRuby and Spinel trees; other targets refuse it. Spinel refuses such a constant used as a namespace, a superclass or a mixin, read as `Object::X` at load, or holding a computed app class. `Rails.application.credentials` answers as an unconfigured store (every key nil, `fetch` of a missing key raises), since the master key is not in the tree; `ActiveSupport::KeyGenerator` / `CachingKeyGenerator` derive by PBKDF2-SHA256 (a `load_defaults 7.0` app's digest; SHA1 is not available). A source gem's `Mod.setup do |config| … end`, where `setup` is `yield self`, runs at boot. |
| Caching | Fragment caching (`cache` in views, keyed by record) and `Rails.cache.fetch`, in-process. |
| Gems | The census names what is modeled. Modeled today: bcrypt, image_processing/ruby-vips (Spinel), inertia_rails (`render inertia:` with a literal component and props, `inertia_share`, optional and deferred props written inline as `InertiaRails.optional { }` or `InertiaRails.defer { }`, partial reloads, the version check, `inertia: { errors: }` redirects; no SSR, no merge/scroll/once props, no dot-path partial keys, no optional or deferred wrapper returned from a helper method), invisible_captcha, pretender, representable (`Representable::Decorator` with `include Representable::JSON`: `property` / `collection`, rendered as JSON; Roar is not), rqrcode, useragent, web-push, net-http-persistent, concurrent-ruby's thread pool, importmap-rails, turbo-rails, stimulus-rails, tailwindcss-rails, jbuilder, webauthn (the gem on Ruby and JRuby, the spinel-webauthn spin package on Spinel, refused elsewhere), propshaft. devise is compiled from its installed source (warden, orm_adapter and responders with it) for its routes; its controller helpers are typed but no target ships Devise or Warden at run time. addressable (URI parsing and its errors, query values, IDNA, Template) runs as the installed gem on the Ruby-family lanes and is compiled from its installed source, with public_suffix, for Spinel. phlex and phlex-rails are never compiled from source, since Phlex defines its element methods and compiles its templates at run time; a Phlex component (a class that renders through `Phlex::HTML`, directly or through an app base class) is rewritten at ingest into plain Ruby that appends to an output buffer: the standard and void HTML elements with their attributes (a literal value serialized while rewriting, any other by a port of Phlex's serializer at run time; escaped, and `javascript:` references left out, as the locked Phlex 2 or 3 does), text and a block's implicit output, `plain`, `whitespace`, `comment`, `doctype`, `raw(safe(...))`, `before_template`/`after_template`, `render?`, and `render` of another component with or without a content block (`yield`, `yield(x)` and `block_given?` in the rendered component, a block on `new` in Phlex 2, `with_content` in Phlex 3, which keeps the block for a later `call`), and Phlex 3's `call(rerenderable: true)`. A call named like an element that the component, an app base class or an app module they include defines stays a call to that method. Anything else (a `style:` value known only at run time, a `**` splat of attributes, an Array or a run-time value for an attribute Phlex joins with commas such as `img(srcset:)`, an `around_template` or `format_object` override, a heredoc, `render` of anything but a component's `new`, `self.div`, an element name a class-body branch or a subclass of the component defines, in Phlex 2 a block given to a component's `new` other than as the argument of Phlex's `render`, in Phlex 3 `render` of a component whose own `with_content` does not end in `self` or `super`, `svg` and `Phlex::SVG` components, a component reopened elsewhere or declared in a test file, an app that opens `Phlex::HTML` itself) refuses the component at its class. Everything else in a Gemfile is either infrastructure (never enters the analysis) or unknown. |

## What is not lowered, anywhere

The analyzer is whole-program and static. Whatever it cannot see
through at compile time it cannot type, and whatever it cannot type it
does not emit:

- **Metaprogramming that constructs names at runtime**: `send` and
  `public_send` with a non-literal method name, `define_method`,
  `method_missing`, `instance_variable_get`/`set`, `const_get`,
  `eval` in any form, `Class.new`, and `obj.extend Mod` on one live
  object (the site — or in a test, the whole test — becomes a raise
  that names the construct, so the rest of the file still compiles).
- **Reopening the framework**: monkey-patches of Rails or core classes
  from initializers (`Module#prepend` into a framework class is
  recorded and skipped on Spinel), `alias_method` inside
  `class << self`.
- **Dynamic loading**: `require` of a file computed at runtime,
  `autoload` of things outside the app's conventions.
- **Anything reached only through an unknown gem's DSL** — the census
  tells you which.
- **Ruby, not Rails**: refinements, `ObjectSpace`, `Fiber`/`Thread`
  used directly by the app, `binding`, `Method` objects.

Each of these is reported by name and location in the survey report,
so the answer for a given app is a list, not a guess. That includes a
class-body macro in a controller that roundhouse does not recognize
(Lobsters' `caches_page`, say): it is listed as a survey gap rather
than dropped in silence, because its effect — a guard, a filter, a
header — would otherwise vanish from the output with no trace.

## Deliberate divergences

Some Rails behaviors are reproduced differently on purpose, because
the Rails behavior depends on a runtime facility the targets don't
have or because it is an accident of implementation. Each is a
decision, recorded with its reasoning in the architecture docs:
[`docs/pipeline/runtime.md` §Deliberate divergences from Rails](../pipeline/runtime.md#deliberate-divergences-from-rails).
The ones a user is most likely to meet: an unsaved record's `id` is
`0`, not `nil`; attribute writers do not type-cast (the column type
is enforced at the boundary instead); conditional GET always answers
fresh; a Turbo stream name is signed only on the Ruby-family targets
(elsewhere it carries an `--unsigned` placeholder); the query cache
replays small results only; `increment!` is a read-modify-write.

Anything not in that section that differs from Rails is a bug, and the
[compare oracle](verifying.md) is how to demonstrate it.

## Security posture

**CSRF is verified on the ruby family** — the CRuby and Spinel lanes,
which is where Campfire deploys. Rails' `load_defaults` 5.2+ implicit
`protect_from_forgery with: :exception` heads every
`ActionController::Base` chain; a written macro re-registers the same
filter (with its `only:` / `except:` / `if:` / `unless:`);
`skip_forgery_protection` removes it. A non-GET request must carry the
session's masked token in the `authenticity_token` param or the
`X-CSRF-Token` header, and a present `Origin` must name the request's
own host; otherwise the answer is Rails' 422. The emitted test harness
turns the check off, as a generated `config/environments/test.rb`
does.

What differs from Rails, and why:

- **Tokens are masked on the ruby family.** Rails' per-render one-time-pad
  XOR lives in `ActionController::AuthenticityToken`; strict-target emit
  of `base.rb` still answers an empty token (no `Current.session`).
- **The Origin check compares hosts, not schemes.** Rails compares
  `request.base_url`. The ruby family now reads `X-Forwarded-Proto`
  (absolute URLs behind a TLS proxy are https, as in Rails), but
  `assume_ssl` is not modeled, so the check still compares hosts only.
- **The session cookie is Rails' `CookieStore`.** The ruby family
  encrypts the session as Rails 8.1 does (AES-256-GCM, the
  "authenticated encrypted cookie" key from `SECRET_KEY_BASE`), as JSON
  with the flash inside it, so a session minted by Rails restores in
  the emitted app and the other way round, value types included.
  `cookies.encrypted` reads and writes the same way; an Action Cable
  connection can authorize from `cookies.encrypted[session_key]`. Not
  modeled: key rotation, the legacy AES-CBC cookies, and overridden
  cookie salts, cipher or serializer; a session gets its `session_id`
  when it is first written, and `reset_session` deletes the cookie
  where Rails keeps one holding a fresh `session_id`. An `expires:` given with a signed or encrypted write is
  dropped: no `Expires` is sent and the value carries no expiry, so it
  reads for as long as the browser keeps it.
- **An unset `SECRET_KEY_BASE` is generated, not fatal.** Rails
  development keeps a generated key in `tmp/local_secret.txt`, and
  production refuses to boot without one. The ruby family generates the
  key on first boot and keeps it in `storage/secret_key_base` (mode
  0600), the directory a deployment already persists for its database.
  Set the variable to share one key across instances, or to carry a key
  over from a Rails deployment.
- **Rails' implicit default is applied on every lane.** Under
  `load_defaults` 5.2+, every `ActionController::Base` controller runs
  `verify_authenticity_token` unless the app opts out. The ruby family
  mints and checks masked tokens; strict targets still issue no token and
  treat an empty session secret as "check none" so POSTs are not 422'd.
- **`with: :null_session` / `:reset_session` still register the 422
  handler.** Those strategies are recognized as forgery filters but are
  not modeled as empty-session / wipe pass-throughs. `prepend:` and a
  custom `store:` remain unmodeled.
- **Action Cable's Origin check follows the app's `config.action_cable`.**
  On the ruby family, a `/cable` handshake passes Rails'
  `allow_request_origin?`: everything when
  `disable_request_forgery_protection` is set; else an `Origin` naming
  the request's own scheme and `Host` (unless `allow_same_origin_as_host`
  is false), or one `===` an entry of `allowed_request_origins` (in
  development, any `localhost` port unless the app lists its own).
  Otherwise the answer is Rails' 404 and the app's `connect` never runs;
  a handshake with no `Origin` is refused, as in Rails. The settings are
  read per environment from `config/application.rb`,
  `config/environments/*.rb` and initializers; a list that is not a
  literal or an Array literal (it might be an Array at run time) is
  refused at build time. Listed values are evaluated per handshake, not
  once at boot. The strict targets' sockets check no Origin.

The strict targets issue no token (`form_authenticity_token` is empty
there) and check none: an app emitted for them is not protected
against cross-site forgery. Put an unprotected app behind something
you trust.
