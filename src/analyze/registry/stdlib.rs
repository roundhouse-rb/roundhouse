//! Ruby stdlib singletons (`File`/`Dir`/`SecureRandom`/…), the
//! `Rails`/`Time`/`Date`/`DateTime` singletons, and the gem-ecosystem
//! catalog fold. Extracted verbatim from `Analyzer::with_adapter`.

use crate::det::HashMap;

use crate::analyze::ClassInfo;
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

pub(in crate::analyze) fn register(classes: &mut HashMap<ClassId, ClassInfo>) {
    register_beside(classes, &Default::default());
}

/// [`register`], for an app that compiles `gem_classes` from their gems' source.
pub(in crate::analyze) fn register_beside(classes: &mut HashMap<ClassId, ClassInfo>, gem_classes: &crate::det::HashSet<ClassId>) {
    // Rails singleton — `Rails.application` / `Rails.logger` /
    // `Rails.cache` / `Rails.env` / `Rails.root` are pervasive
    // call shapes in real Rails code. Each maps to a runtime
    // object that's not modeled structurally here; return
    // `Ty::Untyped` (gradual escape) so method chains off them
    // propagate through dispatch without bottoming out at Var.
    // `Rails.env` is the one we can type concretely as Str.
    let mut rails_cls = ClassInfo::default();
    for m in ["logger", "cache"] {
        rails_cls.class_methods.insert(Symbol::from(m), Ty::Untyped);
    }
    // `Rails.env` is an ActiveSupport::StringInquirer (a String
    // that also answers `development?`/`production?`/… as Bool),
    // not a plain Str — see the StringInquirer dispatch in send.rs.
    rails_cls.class_methods.insert(
        Symbol::from("env"),
        Ty::Class {
            id: ClassId(Symbol::from("ActiveSupport::StringInquirer")),
            args: vec![].into(),
        },
    );
    // `Rails.event` / `Rails.error` — ActiveSupport's EventReporter and
    // ErrorReporter, answered by runtime/ruby/active_support_reporters.rb.
    // Registered here because a runtime `.rbs` does not feed app analysis.
    // A block-taking method answers its block's value, which this table
    // cannot see: `Untyped`.
    let class = |name: &str| Ty::Class { id: ClassId(Symbol::from(name)), args: vec![].into() };
    let sym_hash = || Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
    let untyped_arr = || Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
    let event_reporter = class("ActiveSupport::EventReporter");
    let error_reporter = class("ActiveSupport::ErrorReporter");
    rails_cls.class_methods.insert(Symbol::from("event"), event_reporter.clone());
    rails_cls.class_methods.insert(Symbol::from("error"), error_reporter.clone());
    // `Rails.root` and `Rails.public_path` are Pathnames in Rails; both lanes
    // answer them with runtime/ruby/rails.rb's `Rails::AppPath`, so a call it
    // lacks is an error.
    let app_path = class("Rails::AppPath");
    rails_cls.class_methods.insert(Symbol::from("root"), app_path.clone());
    rails_cls.class_methods.insert(Symbol::from("public_path"), app_path.clone());
    rails_cls.class_methods.insert(Symbol::from("backtrace_cleaner"), class("Rails::BacktraceCleaner"));
    rails_cls.class_methods.insert(Symbol::from("autoloaders"), class("Rails::Autoloaders"));
    register_application_surface(&mut rails_cls, classes);
    classes.insert(ClassId(Symbol::from("Rails")), rails_cls);
    register_stdlib_class(classes, "Rails::Autoloader", &[], &[
        ("ignore", Ty::Nil),
        ("collapse", Ty::Nil),
        ("eager_load", Ty::Nil),
        ("on_load", Ty::Nil),
    ]);
    register_stdlib_class(classes, "Rails::Autoloaders", &[], &[
        ("zeitwerk_enabled?", Ty::Bool),
        ("main", class("Rails::Autoloader")),
        ("once", class("Rails::Autoloader")),
    ]);
    register_stdlib_class(classes, "Rails::AppPath", &[], &[
        ("join", app_path.clone()), ("+", app_path.clone()), ("expand_path", app_path.clone()), ("mkpath", app_path.clone()),
        ("to_s", Ty::Str), ("to_path", Ty::Str), ("read", Ty::Str),
        ("readlines", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }), ("exist?", Ty::Bool), ("file?", Ty::Bool), ("directory?", Ty::Bool),
    ]);
    // runtime/ruby/rails.rb's `Rails::BacktraceCleaner`.
    let cleaner = class("Rails::BacktraceCleaner");
    register_stdlib_class(classes, "Rails::BacktraceCleaner", &[("new", cleaner)], &[
        ("clean", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    ]);
    // runtime/ruby/active_support_reporters.rb's ParameterFilter. `filter`
    // answers a Hash of what it was given, whose values are untyped.
    let parameter_filter = class("ActiveSupport::ParameterFilter");
    register_stdlib_class(classes, "ActiveSupport::ParameterFilter", &[("new", parameter_filter)], &[
        ("filter", Ty::Untyped),
        ("filter_param", Ty::Untyped),
    ]);
    register_stdlib_class(classes, "ActiveSupport", &[
        ("event_reporter", event_reporter.clone()), ("error_reporter", error_reporter.clone()),
        ("event_reporter=", event_reporter.clone()), ("error_reporter=", error_reporter.clone()),
        ("filter_parameters", untyped_arr()), ("filter_parameters=", untyped_arr()),
        ("cast_datetime", Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() }),
    ], &[]);
    register_stdlib_class(classes, "ActiveSupport::EventReporter", &[
        ("new", event_reporter.clone()),
        ("context_store", Ty::Untyped), ("context_store=", Ty::Untyped),
    ], &[
        ("notify", Ty::Nil), ("debug", Ty::Nil),
        ("tagged", Ty::Untyped), ("with_debug", Ty::Untyped),
        ("set_context", sym_hash()), ("clear_context", sym_hash()), ("context", sym_hash()),
        ("subscribe", untyped_arr()), ("unsubscribe", untyped_arr()),
        ("subscribers", untyped_arr()), ("debug_mode?", Ty::Bool),
        ("debug_mode=", Ty::Bool), ("raise_on_error=", Ty::Bool),
        ("reload_payload_filter", Ty::Untyped),
    ]);
    register_stdlib_class(classes, "ActiveSupport::ErrorReporter", &[
        ("new", error_reporter.clone()),
    ], &[
        ("report", Ty::Nil), ("unexpected", Ty::Nil),
        ("handle", Ty::Untyped), ("record", Ty::Untyped), ("disable", Ty::Untyped),
        ("set_context", Ty::Untyped),
        ("subscribe", untyped_arr()), ("unsubscribe", untyped_arr()),
        ("add_middleware", untyped_arr()),
        ("logger", Ty::Untyped), ("logger=", Ty::Untyped),
        ("debug_mode", Ty::Bool), ("debug_mode=", Ty::Bool),
    ]);
    register_stdlib_class(classes, "ActiveSupport::ErrorReporter::UnexpectedError", &[], &[
        ("message", Ty::Str), ("cause", Ty::Untyped), ("backtrace", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    ]);
    // activesupport's execution_context.rb: the per-thread context an
    // error report merges under its own `context:`.
    register_stdlib_class(classes, "ActiveSupport::ExecutionContext", &[
        ("set", Ty::Untyped), ("[]=", Ty::Untyped), ("to_h", sym_hash()),
        ("clear", Ty::Nil), ("push", Ty::Untyped), ("pop", Ty::Untyped), ("flush", Ty::Untyped),
        ("nestable", Ty::Bool), ("nestable=", Ty::Bool), ("after_change", Ty::Untyped),
    ], &[]);

    // GlobalID mint + Locator — unsigned `param`/`uri`/`signed` and the
    // locate / locate_signed class methods. Return types for locate*
    // with a literal `only:` are refined in `body/send.rs` to the named
    // model (nilable); Untyped here is the gradual fallback for a
    // computed `only:`.
    {
        let mut gid = ClassInfo::default();
        for m in ["app", "param", "uri", "signed"] {
            gid.class_methods.insert(Symbol::from(m), Ty::Str);
        }
        classes.insert(ClassId(Symbol::from("GlobalID")), gid);
        let mut locator = ClassInfo::default();
        locator
            .class_methods
            .insert(Symbol::from("locate"), Ty::Untyped);
        locator
            .class_methods
            .insert(Symbol::from("locate_signed"), Ty::Untyped);
        locator
            .class_methods
            .insert(Symbol::from("use"), Ty::Nil);
        classes.insert(ClassId(Symbol::from("GlobalID::Locator")), locator);
        let unscoped_id = ClassId(Symbol::from("GlobalID::Locator::UnscopedLocator"));
        let unscoped_ty = Ty::Class { id: unscoped_id.clone(), args: vec![].into() };
        let mut unscoped = ClassInfo::default();
        unscoped.class_methods.insert(Symbol::from("new"), unscoped_ty);
        unscoped.instance_methods.insert(Symbol::from("locate"), Ty::Untyped);
        unscoped.instance_methods.insert(
            Symbol::from("locate_many"),
            Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        );
        classes.insert(unscoped_id, unscoped);
    }

    // `ActionController::BrowserBlocker.blocked?(user_agent, floors)` —
    // the gate `ingest::allow_browser` synthesizes into a controller
    // body for `allow_browser`, answered by
    // runtime/ruby/action_controller/browser_blocker.rb. Registered
    // here because a runtime `.rbs` does not feed app analysis, and an
    // unresolved send in a controller body is a dispatch error, not a
    // gradual escape.
    let mut blocker = ClassInfo::default();
    blocker.class_methods.insert(Symbol::from("blocked?"), Ty::Bool);
    classes.insert(ClassId(Symbol::from("ActionController::BrowserBlocker")), blocker);

    // `ActionController::RateLimiter.exceeded?(store, key, within, to)` — the
    // counter behind `rate_limit`, called from the filter method
    // `ingest::rate_limit` synthesizes; runtime/ruby/action_controller/
    // rate_limiter.rb answers it. Registered for the same reason.
    let mut limiter = ClassInfo::default();
    limiter.class_methods.insert(Symbol::from("exceeded?"), Ty::Bool);
    classes.insert(ClassId(Symbol::from("ActionController::RateLimiter")), limiter);

    // `ActionController::InvisibleCaptcha.spam?(params)` — the honeypot
    // gate `ingest::invisible_captcha` synthesizes into a controller
    // body; runtime/ruby/action_controller/invisible_captcha.rb answers
    // it. Registered for the same reason as RateLimiter / BrowserBlocker.
    let mut captcha = ClassInfo::default();
    captcha.class_methods.insert(Symbol::from("spam?"), Ty::Bool);
    classes.insert(ClassId(Symbol::from("ActionController::InvisibleCaptcha")), captcha);

    // Time singleton — `Time.now` (Ruby core) / `Time.current`
    // (Rails) / `Time.at` all yield a Time *value*, and `Time.zone`
    // is a TimeZone whose `.now`/`.at`/`.local` likewise yield Time,
    // so modeling it as Time too lets those chains resolve. Time
    // values are already modeled structurally (`time_method` in
    // send.rs) and AR datetime columns type as Time, so these
    // constructors join that same surface — `Time.now.to_i` → Int,
    // `Time.current.utc` → Time — instead of bottoming out at the
    // `Untyped` gradual escape (and dragging every chained call into
    // it). `Time - x` arithmetic still resolves to `Untyped` inside
    // `time_method` because receiver-only dispatch can't tell a
    // Duration arg (→ Time) from a Time arg (→ Float).
    let time_ty = || Ty::Time;
    let mut time_cls = ClassInfo::default();
    time_cls.class_methods.insert(Symbol::from("current"), time_ty());
    time_cls.class_methods.insert(Symbol::from("now"), time_ty());
    time_cls.class_methods.insert(Symbol::from("at"), time_ty());
    time_cls.class_methods.insert(Symbol::from("zone"), Ty::Class {
        id: ClassId(Symbol::from("Time")),
        args: vec![].into(),
    });
    // `Time.zone.tzinfo`, flattened like `Time.zone.now`; `lower::time_calendar` grounds it.
    time_cls.class_methods.insert(Symbol::from("tzinfo"), Ty::Class {
        id: ClassId(Symbol::from("ActiveSupport::TimeZoneInfo")),
        args: vec![].into(),
    });
    time_cls.class_methods.insert(Symbol::from("find_zone"), Ty::Union {
        variants: vec![
            Ty::Class { id: ClassId(Symbol::from("ActiveSupport::TimeZone")), args: vec![].into() },
            Ty::Nil,
        ].into(),
    });
    classes.insert(ClassId(Symbol::from("Time")), time_cls);

    // The seconds-based Duration value class the Ruby-family trees ship
    // (`runtime/spinel/active_support_duration.rb` and its `.rbs`), which
    // `lower::duration` grounds `30.minutes`
    // to. Its surface is what that file defines, so a declared
    // `#: ActiveSupport::Duration` names a modeled dependency. `project`
    // refuses the value on trees that ship no such class.
    let duration_ty = || Ty::Class { id: ClassId(Symbol::from("ActiveSupport::Duration")), args: vec![].into() };
    let units = [
        "seconds", "second", "minutes", "minute", "hours", "hour", "days", "day", "weeks", "week",
        "fortnights", "fortnight", "months", "month", "years", "year",
    ];
    let mut class_side: Vec<(&str, Ty)> = units.iter().map(|u| (*u, duration_ty())).collect();
    // What `lower::duration` writes for `x + 1.day`.
    class_side.extend([("add", Ty::Untyped), ("sub", Ty::Untyped), ("after_time", time_ty()), ("before_time", time_ty())]);
    let int_or_float = || Ty::Union { variants: vec![Ty::Int, Ty::Float].into() };
    register_stdlib_class(classes, "ActiveSupport::Duration", &class_side, &[
        ("ago", time_ty()), ("until", time_ty()), ("before", time_ty()),
        ("from_now", time_ty()), ("since", time_ty()), ("after", time_ty()),
        ("to_i", Ty::Int), ("seconds", int_or_float()), ("value", int_or_float()), ("to_f", Ty::Float), ("to_s", Ty::Str),
        ("zero?", Ty::Bool), ("positive?", Ty::Bool), ("negative?", Ty::Bool),
        ("in_milliseconds", int_or_float()), ("in_seconds", int_or_float()),
        ("in_minutes", Ty::Float), ("in_hours", Ty::Float), ("in_days", Ty::Float),
        ("in_weeks", Ty::Float), ("in_months", Ty::Float), ("in_years", Ty::Float),
        ("+", duration_ty()), ("-", duration_ty()), ("*", duration_ty()), ("-@", duration_ty()),
        ("/", Ty::Untyped),
        ("==", Ty::Bool), ("<", Ty::Bool), ("<=", Ty::Bool), (">", Ty::Bool), (">=", Ty::Bool),
        // Integer `<=>` answers nil for an incomparable operand; Duration
        // forwards there after unwrapping another Duration.
        ("<=>", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
    ]);

    // Date instances are date-only values, including constructors and
    // parsers. The send dispatcher validates their argument contracts;
    // do not duplicate unvalidated return declarations here. DateTime
    // keeps its existing timestamp representation.
    classes.insert(ClassId(Symbol::from("Date")), ClassInfo::default());
    let date_inf = class("Date::Infinity");
    register_stdlib_class(classes, "Date::Infinity", &[("new", date_inf.clone())], &[
        ("<=>", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("+@", date_inf.clone()),
        ("-@", date_inf),
    ]);
    for name in ["DateTime"] {
        let mut cls = ClassInfo::default();
        cls.class_methods.insert(Symbol::from("current"), Ty::Untyped);
        cls.class_methods.insert(Symbol::from("today"), Ty::Untyped);
        cls.class_methods.insert(Symbol::from("now"), Ty::Untyped);
        // The parse family has a concrete answer where `current` /
        // `today` / `now` above do not yet: `Ty::Time` is roundhouse's
        // timestamp type. Upgrading the three older
        // entries would move types in every app that calls them, so it
        // is deliberately not part of this change.
        for parser in ["parse", "strptime", "iso8601", "civil"] {
            cls.class_methods.insert(Symbol::from(parser), Ty::Time);
        }
        classes.insert(ClassId(Symbol::from(name)), cls);
    }

    // Ruby stdlib singletons + Set — referenced by ~every Rails app but
    // not structurally modeled. Register the common call surface so
    // `File.read`, `SecureRandom.hex`, `CGI.escape`, `Set#<<` resolve to
    // a return type instead of "no known method". Return types follow
    // the official rbs gem core/stdlib signatures, narrowed to the
    // concrete cases; opaque/handle returns (`File.open`, `URI.parse`)
    // and unparameterized collection elements degrade to `Untyped` (the
    // gradual escape) so chained calls still flow. Hardcoded like the
    // Rails/Time/Date blocks above — `register_stdlib_class` never
    // clobbers an app-defined method/class of the same name.
    let str_arr = || Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    register_stdlib_class(classes, "SecureRandom", &[
        ("hex", Ty::Str), ("base64", Ty::Str), ("urlsafe_base64", Ty::Str),
        ("base58", Ty::Str), ("base36", Ty::Str), ("uuid", Ty::Str), ("alphanumeric", Ty::Str),
        ("random_bytes", Ty::Str), ("random_number", Ty::Untyped),
    ], &[]);
    // `Random` carries the same `Random::Formatter` surface as
    // SecureRandom since Ruby 3.3 (`Random.uuid` is campfire's test
    // notification body); `rand`/`random_number` answer Int or Float
    // by argument, so they stay gradual.
    register_stdlib_class(classes, "Random", &[
        ("uuid", Ty::Str), ("hex", Ty::Str), ("base64", Ty::Str),
        ("urlsafe_base64", Ty::Str), ("alphanumeric", Ty::Str),
        ("bytes", Ty::Str), ("random_bytes", Ty::Str),
        ("rand", Ty::Untyped), ("random_number", Ty::Untyped),
        ("new_seed", Ty::Int), ("seed", Ty::Int),
    ], &[
        ("rand", Ty::Untyped), ("bytes", Ty::Str), ("seed", Ty::Int),
    ]);
    // `OpenSSL::Random.random_bytes(n)` — lobsters' `Utils.random_str`.
    // The openssl library's own on the ruby family, spinel's
    // `packages/openssl` on spinel.
    register_stdlib_class(classes, "OpenSSL::Random", &[("random_bytes", Ty::Str)], &[]);
    // `Turbo::StreamsChannel` — turbo-rails' CLASS-side broadcast API,
    // the one an app reaches for when the payload is not a record's
    // partial: a rendered component, a counter, a status panel. The
    // record-side surface is registered on every model (it is mixed
    // into `ActiveRecord::Base`); this is the same five actions with
    // the stream, target and markup passed explicitly. They answer the
    // broadcast, which nothing consumes: `Nil`.
    register_stdlib_class(classes, "Turbo::StreamsChannel", &[
        ("broadcast_append_to", Ty::Nil), ("broadcast_prepend_to", Ty::Nil),
        ("broadcast_replace_to", Ty::Nil), ("broadcast_update_to", Ty::Nil),
        ("broadcast_remove_to", Ty::Nil), ("broadcast_refresh_to", Ty::Nil),
        ("broadcast_refresh_later_to", Ty::Nil),
        ("broadcast_action_to", Ty::Nil), ("broadcast_action_later_to", Ty::Nil),
        ("broadcast_render_to", Ty::Nil), ("broadcast_render_later_to", Ty::Nil),
    ], &[]);
    // The id of the request being served (runtime/spinel/turbo_streams.rb), nil outside one.
    register_stdlib_class(classes, "Turbo", &[
        ("current_request_id", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
        ("current_request_id=", Ty::Untyped), ("with_request_id", Ty::Untyped),
    ], &[]);
    // turbo-rails' helper modules, which a component includes (maybe's ApplicationComponent); the runtime defines
    // them empty, as a template's `turbo_frame_tag` is lowered where it is written.
    register_stdlib_class(classes, "Turbo::FramesHelper", &[], &[]);
    register_stdlib_class(classes, "Turbo::StreamsHelper", &[], &[]);
    // `ENV` — a Rails app's configuration seam, and the one stdlib
    // object whose values have a single concrete type: every entry is
    // a String. `fetch` narrows to that, which is right for the two
    // forms an app writes (`fetch(key)` and `fetch(key, "default")`)
    // and a narrowing for the rarer `fetch(key, 3000)` / block forms —
    // the same trade the neighbours above make.
    let str_or_nil = || Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let environment_methods = &[
        ("fetch", Ty::Str), ("[]", str_or_nil()), ("[]=", Ty::Str),
        ("key?", Ty::Bool), ("has_key?", Ty::Bool), ("include?", Ty::Bool),
        ("member?", Ty::Bool), ("key", str_or_nil()), ("delete", str_or_nil()),
        ("keys", str_arr()), ("values", str_arr()),
        ("to_h", Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) }),
        ("replace", Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) }),
    ];
    register_stdlib_class(classes, "ENV", environment_methods, &[]);
    register_stdlib_class(classes, "_RoundhouseEnvironment", &[], environment_methods);
    // `Pathname` — `Rails.root.join(...)` territory. The path-returning
    // methods answer a Pathname so a chain stays typed to its `to_s`.
    let pathname = || Ty::Class { id: ClassId(Symbol::from("Pathname")), args: vec![].into() };
    register_stdlib_class(classes, "Pathname", &[
        ("new", pathname()), ("pwd", pathname()), ("getwd", pathname()),
    ], &[
        ("relative_path_from", pathname()), ("join", pathname()),
        // `Pathname(a) + Pathname(b)`: a path join (`/` is its alias), in CRuby and spinel's package.
        ("+", pathname()), ("/", pathname()),
        ("basename", pathname()), ("dirname", pathname()), ("expand_path", pathname()),
        ("parent", pathname()), ("realpath", pathname()),
        ("to_s", Ty::Str), ("to_path", Ty::Str), ("extname", Ty::Str),
        ("read", Ty::Str), ("write", Ty::Int),
        ("exist?", Ty::Bool), ("file?", Ty::Bool), ("directory?", Ty::Bool),
        ("absolute?", Ty::Bool), ("relative?", Ty::Bool),
        ("children", Ty::Array { elem: std::sync::Arc::new(pathname()) }),
    ]);
    // `ActiveSupport::SecurityUtils.secure_compare` — the constant-time
    // comparison every hand-rolled token or basic-auth check calls.
    register_stdlib_class(classes, "ActiveSupport::SecurityUtils", &[
        ("secure_compare", Ty::Bool), ("fixed_length_secure_compare", Ty::Bool),
    ], &[]);
    register_stdlib_class(classes, "ActiveSupport::Digest", &[
        ("hexdigest", Ty::Str),
        ("hexdigest_from_digest", Ty::Str),
        ("hash_digest_class", Ty::Untyped),
        ("hash_digest_class=", Ty::Untyped),
    ], &[]);
    register_stdlib_class(classes, "ActionController::HttpAuthentication::Basic", &[
        ("user_name_and_password", str_arr()),
        ("encode_credentials", Ty::Str),
        ("decode_credentials", Ty::Str),
    ], &[]);
    let tempfile = || Ty::Class { id: ClassId(Symbol::from("Tempfile")), args: vec![].into() };
    let file = || Ty::Class { id: ClassId(Symbol::from("File")), args: vec![].into() };
    let bool_or_nil = || Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() };
    let tempfile_class_open = Ty::Fn(Box::new(crate::ty::FnTy {
        params: Vec::new().into(),
        ret: std::sync::Arc::new(tempfile()),
        block: Some(std::sync::Arc::new(tempfile())),
        effects: Default::default(),
    }));
    let tempfile_class_create = Ty::Fn(Box::new(crate::ty::FnTy {
        params: Vec::new().into(),
        ret: std::sync::Arc::new(file()),
        block: Some(std::sync::Arc::new(file())),
        effects: Default::default(),
    }));
    let tempfile_instance_open = Ty::Fn(Box::new(crate::ty::FnTy {
        params: Vec::new().into(),
        ret: std::sync::Arc::new(file()),
        block: None,
        effects: Default::default(),
    }));
    register_stdlib_class(classes, "Tempfile", &[
        ("new", tempfile()), ("open", tempfile_class_open), ("create", tempfile_class_create),
    ], &[
        ("open", tempfile_instance_open),
        ("path", str_or_nil()), ("to_path", Ty::Str),
        ("read", Ty::Str), ("write", Ty::Int), ("puts", Ty::Nil), ("print", Ty::Nil),
        ("rewind", Ty::Int), ("flush", file()), ("binmode", file()),
        ("close", Ty::Nil), ("close!", Ty::Nil), ("unlink", bool_or_nil()),
        ("size", Ty::Int), ("pos", Ty::Int),
    ]);
    register_stdlib_class(classes, "File", &[
        ("read", Ty::Str), ("binread", Ty::Str), ("write", Ty::Int), ("binwrite", Ty::Int),
        ("exist?", Ty::Bool), ("exists?", Ty::Bool), ("file?", Ty::Bool),
        ("directory?", Ty::Bool), ("open", Ty::Untyped),
        ("unlink", Ty::Int), ("delete", Ty::Int), ("rename", Ty::Int),
        ("join", Ty::Str), ("basename", Ty::Str), ("dirname", Ty::Str),
        ("extname", Ty::Str), ("expand_path", Ty::Str), ("size", Ty::Int),
        // CRuby: `File.mtime/atime/ctime(path) -> Time`.
        ("mtime", Ty::Time), ("atime", Ty::Time), ("ctime", Ty::Time),
    ], &[
        ("path", Ty::Str), ("to_path", Ty::Str), ("size", Ty::Int), ("pos", Ty::Int),
        ("mtime", Ty::Time), ("atime", Ty::Time), ("ctime", Ty::Time),
    ]);
    register_stdlib_class(classes, "Dir", &[
        ("entries", str_arr()), ("glob", str_arr()), ("[]", str_arr()),
        ("exist?", Ty::Bool), ("exists?", Ty::Bool), ("mkdir", Ty::Int),
        ("rmdir", Ty::Int), ("mktmpdir", Ty::Str),
        ("pwd", Ty::Str), ("home", Ty::Str),
    ], &[]);
    register_stdlib_class(classes, "Rake::Task", &[
        ("[]", Ty::Untyped),
        ("task_defined?", Ty::Bool),
        // App code may call the gem. The runtime's own `define_task`
        // is the typed fallback in `rake/task.rbs`; the gem replaces it.
        ("define_task", Ty::Untyped),
    ], &[
        ("reenable", Ty::Nil),
        ("all_prerequisite_tasks", Ty::Untyped),
        ("invoke", Ty::Nil),
    ]);
    register_stdlib_class(classes, "ActiveRecord", &[
        ("dump_schema_after_migration", Ty::Bool),
        ("dump_schema_after_migration=", Ty::Bool),
    ], &[]);
    register_stdlib_class(classes, "ActiveRecord::Tasks::DatabaseTasks", &[
        ("env", Ty::Str),
        ("env=", Ty::Str),
        ("migrations_paths", Ty::Untyped),
        ("migrations_paths=", Ty::Untyped),
        ("seed_loader", Ty::Untyped),
        ("seed_loader=", Ty::Untyped),
        ("with_temporary_connection", Ty::Untyped),
        ("load_schema", Ty::Nil),
        ("prepare_all", Ty::Nil),
        ("migrate", Ty::Nil),
        ("migration_connection_pool", Ty::Untyped),
    ], &[]);
    // `ERB.new(template, trim_mode: "-").result_with_hash(values)`: the
    // template half of ERB (spinel's packages/erb, required by
    // runtime/spinel/erb_spinel.rb). `src` is the generated Ruby source.
    register_stdlib_class(classes, "ERB", &[], &[
        ("result", Ty::Str), ("result_with_hash", Ty::Str), ("src", Ty::Str),
    ]);
    {
        let db = classes.entry(ClassId(Symbol::from("Db"))).or_default();
        db.class_methods.entry(Symbol::from("capture_sql")).or_insert(Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
        db.class_methods.entry(Symbol::from("escape_string")).or_insert(Ty::Str);
    }
    // Psych/YAML: campfire's Purchaser loads `config/purchased_by.yml`
    // via `YAML.load_file`. Register the class-side surface the corpus
    // writes so the constant is modeled (not a silent raise stub) and
    // ruby-family emit keeps the call. Return types stay gradual: the
    // document shape is whatever the file held. `YAML` is `Psych`
    // (yaml.rb: `YAML = Psych`), so the two names answer the same surface.
    for yaml in ["YAML", "Psych"] {
        register_stdlib_class(classes, yaml, &[
            ("load", Ty::Untyped), ("load_file", Ty::Untyped),
            ("safe_load", Ty::Untyped), ("safe_load_file", Ty::Untyped),
            ("unsafe_load", Ty::Untyped), ("unsafe_load_file", Ty::Untyped),
            ("dump", Ty::Str), ("safe_dump", Ty::Str),
        ], &[]);
    }
    // rexml (a bundled gem, spinel's packages/rexml): `REXML::Document.new(xml)`
    // and the tree under it. A Document is an Element in REXML; the
    // elements it hands out stay gradual.
    register_stdlib_class(classes, "REXML", &[], &[]);
    classes.entry(ClassId(Symbol::from("REXML"))).or_default().is_module = true;
    register_stdlib_class(classes, "REXML::Document", &[], &[
        ("root", Ty::Untyped), ("elements", Ty::Untyped),
        ("add_element", Ty::Untyped), ("get_elements", Ty::Untyped),
        ("attribute", Ty::Untyped), ("text", Ty::Untyped),
        ("to_s", Ty::Str),
    ]);
    // Framework modules an app `include`s that emit already handles
    // (Attachable sgid, Turbo stream names, ActiveModel callbacks,
    // SanitizeHelper). Empty module markers so the unresolved-include
    // gate does not refuse known seams; methods come from lowering /
    // other registry entries.
    for name in [
        "ActionText::Attachable",
        "Turbo::Streams::StreamName",
        "Turbo::Streams::StreamName::ClassMethods",
        "Turbo::Streams::ActionHelper",
        "Turbo::Broadcastable",
        "ActiveModel::Validations::Callbacks",
        "ActionView::Helpers::SanitizeHelper",
    ] {
        let info = classes.entry(ClassId(Symbol::from(name))).or_default();
        info.is_module = true;
    }
    // SanitizeHelper readers Opengraph::Metadata calls after include.
    if let Some(sanitize) = classes.get_mut(&ClassId(Symbol::from("ActionView::Helpers::SanitizeHelper"))) {
        for m in ["sanitize", "strip_tags", "sanitize_css"] {
            sanitize.instance_methods.entry(Symbol::from(m)).or_insert(Ty::Str);
        }
    }
    register_stdlib_class(classes, "ActionView::Resolver", &[], &[]);
    register_stdlib_class(classes, "ActionView::RenderParser", &[], &[
        ("render_calls", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    ]);
    // Kernel's module functions called on the module itself (Doorkeeper's `::Kernel.warn <<~WARNING`).
    register_stdlib_class(classes, "Kernel", &[
        ("warn", Ty::Nil), ("puts", Ty::Nil), ("print", Ty::Nil), ("format", Ty::Str), ("sprintf", Ty::Str),
    ], &[]);
    classes.entry(ClassId(Symbol::from("Kernel"))).or_default().is_module = true;
    register_stdlib_class(classes, "Math", &[
        ("sqrt", Ty::Float), ("cbrt", Ty::Float), ("log", Ty::Float),
        ("log2", Ty::Float), ("log10", Ty::Float), ("exp", Ty::Float),
        ("sin", Ty::Float), ("cos", Ty::Float), ("tan", Ty::Float),
        ("atan", Ty::Float), ("atan2", Ty::Float), ("hypot", Ty::Float),
        ("pow", Ty::Float),
    ], &[]);
    register_stdlib_class(classes, "CGI", &[
        ("escape", Ty::Str), ("unescape", Ty::Str),
        ("escapeHTML", Ty::Str), ("unescapeHTML", Ty::Str),
        ("escape_html", Ty::Str), ("unescape_html", Ty::Str),
    ], &[]);
    register_stdlib_class(classes, "ERB::Util", &[
        ("html_escape", Ty::Str), ("h", Ty::Str),
        ("url_encode", Ty::Str), ("u", Ty::Str), ("json_escape", Ty::Str),
        ("html_escape_once", Ty::Str), ("xml_name_escape", Ty::Str),
    ], &[]);
    // ActiveSupport's `Digest::UUID.uuid_v4` is `SecureRandom.uuid`
    // (`lower::random_formatter` writes it so). `uuid_v5` / `uuid_v3`
    // hash a namespace and are not registered: they stay refused.
    register_stdlib_class(classes, "Digest::UUID", &[("uuid_v4", Ty::Str)], &[]);
    // `Digest::MD5.file(path)` is `new.file(path)`: an instance of the
    // digest class holding the file's bytes, read back with the same
    // three readers (spinel's packages/digest answers an object with them).
    // `Digest::BLAKE3` is the digest gem's from 3.3.0 (Ruby 4.0 bundles
    // 3.2.1); `project.rs::report_digest_blake3` keeps it to the targets
    // that carry it.
    for digest in ["Digest::MD5", "Digest::SHA1", "Digest::SHA256", "Digest::SHA384", "Digest::SHA512", "Digest::BLAKE3"] {
        let instance = Ty::Class { id: ClassId(Symbol::from(digest)), args: vec![].into() };
        register_stdlib_class(classes, digest, &[
            ("hexdigest", Ty::Str), ("digest", Ty::Str),
            ("base64digest", Ty::Str), ("file", instance),
        ], &[
            ("hexdigest", Ty::Str), ("digest", Ty::Str),
            ("base64digest", Ty::Str), ("to_s", Ty::Str),
        ]);
    }
    // `useragent` + `platform_agent`, now PORTED into
    // `runtime/ruby/user_agent.rb` rather than stubbed. Method lists are
    // that file's `.rbs` verbatim, so the analyzer and a strict target
    // agree; `PlatformAgent` is here because `ApplicationPlatform <
    // PlatformAgent` names it at LOAD time, and without the analyzer
    // knowing the pair campfire's `UserAgent.parse(ua).browser` in a
    // partial read out as `no known method parse on Class {
    // UserAgent }`.
    let user_agent_ty = Ty::Class { id: ClassId(Symbol::from("UserAgent")), args: vec![].into() };
    let user_agent_version_ty = Ty::Class { id: ClassId(Symbol::from("UserAgent::Version")), args: vec![].into() };
    register_stdlib_class(classes, "UserAgent", &[
        ("parse", user_agent_ty.clone()),
    ], &[
        ("browser", Ty::Str), ("platform", Ty::Str), ("version", Ty::Str),
        ("os", Ty::Str), ("bot?", Ty::Bool),
    ]);
    // `UserAgent::Version` matches `runtime/ruby/user_agent.rbs` verbatim.
    // `clamp` is intentionally omitted (unsupported); `!=` resolves via
    // `universal_method`.
    register_stdlib_class(classes, "UserAgent::Version", &[
        ("new", user_agent_version_ty),
    ], &[
        ("nil?", Ty::Bool),
        ("to_a", Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Int, Ty::Str].into() }) }),
        ("to_str", Ty::Str),
        ("to_s", Ty::Str),
        ("inspect", Ty::Str),
        ("eql?", Ty::Bool),
        ("==", Ty::Bool),
        ("<=>", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("<", Ty::Bool),
        ("<=", Ty::Bool),
        (">", Ty::Bool),
        (">=", Ty::Bool),
        ("between?", Ty::Bool),
    ]);
    register_stdlib_class(classes, "PlatformAgent", &[], &[
        ("browser", Ty::Str), ("version", Ty::Str), ("os", Ty::Str),
        ("match?", Ty::Bool), ("user_agent", user_agent_ty),
    ]);
    // The i18n gem's `I18n::Locale::Tag`, ported into
    // `runtime/ruby/i18n_locale_tag.rb`; that file's `.rbs` by hand, not
    // parsed, because the parsed table does not tell a class's singleton
    // methods from its instance methods.
    let simple = Ty::Class { id: ClassId(Symbol::from("I18n::Locale::Tag::Simple")), args: vec![].into() };
    let rfc = Ty::Class { id: ClassId(Symbol::from("I18n::Locale::Tag::Rfc4646")), args: vec![].into() };
    let subtag = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let strs = |elem: Ty| Ty::Array { elem: std::sync::Arc::new(elem) };
    register_stdlib_class(classes, "I18n::Locale::Tag", &[("tag", simple.clone())], &[]);
    register_stdlib_class(classes, "I18n::Locale::Tag::Simple", &[("tag", simple)], &[
        ("subtags", strs(Ty::Str)), ("to_sym", Ty::Sym),
        ("to_s", Ty::Str), ("to_a", strs(Ty::Str)),
    ]);
    register_stdlib_class(classes, "I18n::Locale::Tag::Rfc4646", &[
        ("tag", Ty::Union { variants: vec![rfc, Ty::Nil].into() }),
    ], &[
        ("language", subtag.clone()), ("script", subtag.clone()), ("region", subtag.clone()),
        ("variant", subtag.clone()), ("extension", subtag.clone()), ("privateuse", subtag.clone()),
        ("grandfathered", subtag.clone()), ("to_sym", Ty::Sym), ("to_s", Ty::Str),
        ("to_a", strs(subtag)),
    ]);
    // `typeid`, PORTED into `runtime/ruby/typeid.rb` as a module whose
    // `new` answers a plain String (the gem's `TypeID < String` is a
    // builtin subclass the strict targets do not carry). Registered so
    // lobsters' Token concern — `self.token ||= TypeID.new(prefix)` —
    // types its token as the String column it is written into.
    register_stdlib_class(classes, "TypeID", &[("new", Ty::Str)], &[]);
    // `ActionText::ContentHelper.allowed_attributes`, from
    // `runtime/ruby/action_text.rbs` — the one façade reader campfire's
    // `ContentFilters::SanitizeAttributes` needs typed:
    //
    //     ActionText::ContentHelper.allowed_attributes ||
    //       (sanitizer_class.allowed_attributes +
    //        ActionText::Attachment::ATTRIBUTES).to_a
    //
    // The right arm goes through a CLASS OBJECT
    // (`ContentHelper.sanitizer.class`), and neither we nor spinel can
    // dispatch statically on one — our `Ty` has no singleton and
    // spinel's `sp_Class` is dynamic. So the right arm is
    // `Array[untyped]` whatever we do here, and the result was handed
    // to a `sanitize` this same file declares takes `Array[String]`.
    // Two descriptions of one list, contradicting, and on spinel the
    // contradiction surfaces as far from its cause as it can:
    // `incompatible pointer types passing 'sp_PolyArray *' to parameter
    // of type 'sp_StrArray *'`, from the C compiler, with the campfire
    // binary failing to LINK.
    //
    // Typing the LEFT arm is what closes it, because `||` now folds to
    // a left that cannot be falsy — see `analyze::body`. The runtime
    // answers Rails' computed list rather than Rails' unconfigured
    // `nil`; that divergence is in `docs/pipeline/runtime.md`, and it
    // is why this entry is here rather than the whole module.
    //
    // `runtime/ruby/**/*.rbs` does not feed app analysis — only the
    // runtime-sweep test builds a registry from it — so a façade the
    // app calls has to be named here to be known.
    register_stdlib_class(classes, "ActionText::ContentHelper", &[
        ("allowed_attributes", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    ], &[]);
    // `IPAddr` — the class `runtime/ruby/ipaddr.rb` ports. Only the
    // surface that file implements is registered, so a call beyond it
    // stays an honest gap rather than a method that types and then
    // raises. `IPAddr.new(x)` reaches the universal `.new`, so the
    // predicates are looked up as INSTANCE methods on the result.
    // `Regexp` and `MatchData` — Ruby's own, and the pair a PORT needs
    // most. `runtime/ruby/user_agent.rb` tokenizes with
    // `MATCHER.match(s)` and then reads `m[0]`, and with `match`
    // unregistered every read off `m` was gradual: 45 untyped
    // sub-expressions from one method, which is what the
    // `Ty::Untyped` ratchet in `tests/runtime_src_integration.rs` is
    // there to catch.
    //
    // ONLY the surface both lanes implement, the same rule IPAddr and
    // Net::HTTP follow. `MatchData#[]` answers `String?` because a
    // group that did not participate is nil, and pretending otherwise
    // would hand a strict target a non-null it has to trust.
    let match_data = Ty::Class { id: ClassId(Symbol::from("MatchData")), args: vec![].into() };
    let str_or_nil_m = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    register_stdlib_class(classes, "Regexp", &[
        // Class side: escaping is a pure String -> String function, `last_match` reads the
        // `$~` of the previous match, `union` builds a Regexp.
        ("escape", Ty::Str),
        ("quote", Ty::Str),
        ("last_match", Ty::Union { variants: vec![match_data.clone(), Ty::Nil].into() }),
        ("union", Ty::Class { id: ClassId(Symbol::from("Regexp")), args: vec![].into() }),
    ], &[
        ("match", Ty::Union { variants: vec![match_data.clone(), Ty::Nil].into() }),
        ("match?", Ty::Bool),
        ("=~", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("===", Ty::Bool),
        ("source", Ty::Str),
    ]);
    register_stdlib_class(classes, "MatchData", &[], &[
        ("[]", str_or_nil_m.clone()),
        ("to_s", Ty::Str),
        ("pre_match", Ty::Str),
        ("post_match", Ty::Str),
        ("captures", Ty::Array { elem: std::sync::Arc::new(str_or_nil_m) }),
        ("size", Ty::Int),
        ("length", Ty::Int),
        // nil for a group that took no part, as `[]`.
        ("begin", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("end", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
    ]);
    // `Zlib` — `crc32` is the whole ported surface (see
    // `runtime/ruby/zlib.rb`); registering only it keeps a call to
    // `Zlib.deflate` an honest gap instead of a method that types and
    // then fails to resolve.
    // `gzip` is Ruby's own on the ruby family and spinel's
    // `packages/zlib` on spinel, so it types here and a strict target,
    // whose port has no deflate, refuses the call by name
    // (`project::RUBY_SPINEL_ONLY_METHODS`).
    register_stdlib_class(classes, "Zlib", &[
        ("crc32", Ty::Int),
        ("gzip", Ty::Str),
    ], &[]);
    // `SQLite3::Database` — the sqlite3 gem on the ruby family, and
    // `runtime/spinel/sqlite3_database.rb` (the same surface over the FFI)
    // on spinel. ONLY that surface: campfire's `ResponseCache` keeps a
    // read-only observer (`new(path, readonly: true)`,
    // `get_first_value("PRAGMA data_version")`, `close`) and its WAL
    // checkpointer opens a block-form connection, sets
    // `busy_handler_timeout=` and `execute`s a pragma. A row is an Array
    // of column values.
    let sqlite_db = Ty::Class { id: ClassId(Symbol::from("SQLite3::Database")), args: vec![].into() };
    let sqlite_stmt = Ty::Class { id: ClassId(Symbol::from("SQLite3::Statement")), args: vec![].into() };
    let sqlite_row = Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
    let sqlite_row_or_nil = Ty::Union { variants: vec![sqlite_row.clone(), Ty::Nil].into() };
    let sqlite_each = Ty::Fn(Box::new(crate::ty::FnTy {
        params: Vec::new().into(),
        ret: std::sync::Arc::new(sqlite_stmt.clone()),
        block: Some(std::sync::Arc::new(sqlite_row.clone())),
        effects: Default::default(),
    }));
    register_stdlib_class(classes, "SQLite3::Statement", &[], &[
        ("bind_params", sqlite_stmt.clone()),
        ("columns", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
        ("step", sqlite_row_or_nil.clone()),
        ("each", sqlite_each),
        ("reset!", sqlite_stmt.clone()),
        ("closed?", Ty::Bool),
        ("close", Ty::Nil),
    ]);
    let sqlite_prepare = Ty::Fn(Box::new(crate::ty::FnTy {
        params: Vec::new().into(),
        ret: std::sync::Arc::new(sqlite_stmt.clone()),
        block: Some(std::sync::Arc::new(sqlite_stmt.clone())),
        effects: Default::default(),
    }));
    register_stdlib_class(classes, "SQLite3::Database", &[
        ("new", sqlite_db.clone()),
        ("open", sqlite_db.clone()),
    ], &[
        ("execute", Ty::Array { elem: std::sync::Arc::new(sqlite_row.clone()) }),
        ("get_first_row", sqlite_row_or_nil.clone()),
        ("get_first_value", Ty::Untyped),
        ("close", Ty::Nil),
        ("closed?", Ty::Bool),
        ("readonly?", Ty::Bool),
        ("busy_timeout=", Ty::Int),
        ("busy_handler_timeout=", Ty::Int),
        ("authorizer=", Ty::Untyped),
        // A schema-owning app (a search index kept in SQLite): the
        // batch answers its last statement's first row; `transaction`
        // answers its block's value (true without one).
        ("execute_batch", sqlite_row_or_nil),
        ("transaction", Ty::Untyped),
        ("commit", Ty::Bool),
        ("rollback", Ty::Bool),
        ("transaction_active?", Ty::Bool),
        ("prepare", sqlite_prepare),
        ("changes", Ty::Int),
        ("last_insert_row_id", Ty::Int),
    ]);
    // `ActionDispatch::Integration::Session`, a request the app answers in
    // process (runtime/spinel/integration_session.rb and its ruby-tree
    // twin): only the GET/HEAD surface those implement.
    let test_response = Ty::Class { id: ClassId(Symbol::from("ActionDispatch::TestResponse")), args: vec![].into() };
    register_stdlib_class(classes, "ActionDispatch::TestResponse", &[], &[
        ("status", Ty::Int),
        ("body", Ty::Str),
        ("headers", Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) }),
    ]);
    let session = Ty::Class { id: ClassId(Symbol::from("ActionDispatch::Integration::Session")), args: vec![].into() };
    register_stdlib_class(classes, "ActionDispatch::Integration::Session", &[
        ("new", session),
    ], &[
        ("host", Ty::Str),
        ("host!", Ty::Str),
        ("https!", Ty::Bool),
        ("https?", Ty::Bool),
        ("get", Ty::Int),
        ("head", Ty::Int),
        ("response", Ty::Union { variants: vec![test_response, Ty::Nil].into() }),
    ]);
    // lib/solid_queue.rb's module settings the models read (runtime/spinel/solid_queue.rb).
    {
        let duration = Ty::Class { id: ClassId(Symbol::from("ActiveSupport::Duration")), args: vec![].into() };
        let sq = classes.entry(ClassId(Symbol::from("SolidQueue"))).or_default();
        sq.is_module = true;
        sq.class_methods.insert(Symbol::from("holds_the_queue"), Ty::Bool);
        sq.class_methods.insert(Symbol::from("use_skip_locked"), Ty::Bool);
        sq.class_methods.insert(Symbol::from("preserve_finished_jobs"), Ty::Bool);
        sq.class_methods.insert(Symbol::from("preserve_finished_jobs?"), Ty::Bool);
        sq.class_methods.insert(Symbol::from("process_alive_threshold"), duration.clone());
        sq.class_methods.insert(Symbol::from("clear_finished_jobs_after"), duration.clone());
        sq.class_methods.insert(Symbol::from("default_concurrency_control_period"), duration);
        sq.class_methods.insert(Symbol::from("connects_to"), Ty::Nil);
        sq.class_methods.insert(Symbol::from("instrument"), Ty::Untyped);
        sq.class_methods.insert(Symbol::from("time_zone"), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
        sq.class_methods.insert(Symbol::from("next_major_version"), Ty::Int);
        sq.class_methods.insert(Symbol::from("deprecator"), Ty::Class { id: ClassId(Symbol::from("SolidQueue::Deprecator")), args: vec![].into() });
    }
    register_stdlib_class(classes, "SolidQueue::Deprecator", &[], &[("warn", Ty::Nil)]);
    // importmap-rails' map object (runtime/spinel/importmap.rb), an engine's `mattr_accessor :importmap` default.
    let map = Ty::Class { id: ClassId(Symbol::from("Importmap::Map")), args: vec![].into() };
    let by_name = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
    register_stdlib_class(
        classes,
        "Importmap::Map",
        &[("new", map.clone())],
        &[
            ("draw", map),
            ("pin", Ty::Untyped),
            ("pin_all_from", Ty::Untyped),
            ("enable_integrity!", Ty::Bool),
            ("packages", by_name.clone()),
            ("directories", by_name.clone()),
            ("to_json", Ty::Str),
            ("digest", Ty::Str),
            ("preloaded_module_paths", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
            ("preloaded_module_packages", by_name),
        ],
    );
    // Ruby's `Hash.ruby2_keywords_hash(hash)`: a copy of the Hash, flagged to splat as keywords.
    classes.entry(ClassId(Symbol::from("Hash"))).or_default().class_methods.entry(Symbol::from("ruby2_keywords_hash")).or_insert(
        Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) },
    );
    // Not an element type for `ActiveJob::Arguments.deserialize`: its arguments are the wire's, any JSON value.
    {
        let args = classes.entry(ClassId(Symbol::from("ActiveJob::Arguments"))).or_default();
        args.is_module = true;
        args.class_methods.entry(Symbol::from("deserialize")).or_insert(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        args.class_methods.entry(Symbol::from("serialize")).or_insert(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
    }
    // `ActiveJob::Base.execute(job_data)`, the job a claimed solid_queue execution runs (runtime/spinel/solid_queue_runner.rb).
    {
        let base = classes.entry(ClassId(Symbol::from("ActiveJob::Base"))).or_default();
        base.class_methods.entry(Symbol::from("execute")).or_insert(Ty::Nil);
        base.class_methods.entry(Symbol::from("queue_adapter_name")).or_insert(Ty::Str);
        base.class_methods.entry(Symbol::from("queue_adapter=")).or_insert(Ty::Nil);
        base.class_methods.entry(Symbol::from("log_arguments=")).or_insert(Ty::Nil);
    }
    {
        let jobs = classes.entry(ClassId(Symbol::from("ActiveJob"))).or_default();
        jobs.is_module = true;
        jobs.class_methods.entry(Symbol::from("perform_all_later")).or_insert(Ty::Nil);
    }
    {
        let delivery = classes.entry(ClassId(Symbol::from("ActionMailer::MailDeliveryJob"))).or_default();
        delivery.parent = Some(ClassId(Symbol::from("ActiveJob::Base")));
    }
    {
        let adapter_id = ClassId(Symbol::from("ActiveJob::QueueAdapters::AsyncAdapter"));
        let adapter_ty = Ty::Class { id: adapter_id.clone(), args: vec![].into() };
        classes.entry(adapter_id).or_default().class_methods.entry(Symbol::from("new")).or_insert(adapter_ty);
    }
    // A job's fields and hooks (runtime/spinel/active_job_serialization.rb); `project::report_ruby_only_sends` refuses them off the ruby family.
    {
        let base = classes.entry(ClassId(Symbol::from("ActiveJob::Base"))).or_default();
        let opt = |t: Ty| Ty::Union { variants: vec![t, Ty::Nil].into() };
        let time = || Ty::Class { id: ClassId(Symbol::from("Time")), args: vec![].into() };
        for (name, ty) in [
            ("job_id", opt(Ty::Str)), ("queue_name", opt(Ty::Str)), ("priority", opt(Ty::Int)),
            ("scheduled_at", opt(time())), ("enqueued_at", opt(time())), ("executions", opt(Ty::Int)),
            ("provider_job_id", Ty::Untyped), ("successfully_enqueued?", Ty::Bool),
            ("serialize", Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) }),
            ("run_callbacks", Ty::Untyped),
            ("enqueue_error", opt(Ty::Class { id: ClassId(Symbol::from("ActiveJob::EnqueueError")), args: vec![].into() })),
            ("concurrency_key", opt(Ty::Str)),
            ("concurrency_key_of", Ty::Str),
            // Not the job's own type or nil: an aborted enqueue answers false.
            ("enqueue", Ty::Untyped),
        ] {
            base.instance_methods.entry(Symbol::from(name)).or_insert(ty);
        }
    }
    {
        let ar = classes.entry(ClassId(Symbol::from("ActiveRecord"))).or_default();
        ar.is_module = true;
        ar.class_methods.entry(Symbol::from("after_all_transactions_commit")).or_insert(Ty::Nil);
    }
    // Not on an app without solid_queue's records: only the runner that ships with them defines the two (runtime/spinel/solid_queue_runner.rb).
    if classes.contains_key(&ClassId(Symbol::from("SolidQueue::Job"))) {
        let base = classes.entry(ClassId(Symbol::from("ActiveJob::Base"))).or_default();
        for name in ["batch_id", "callback_batch_id"] {
            base.instance_methods.entry(Symbol::from(name)).or_insert(Ty::Untyped);
        }
    }
    register_stdlib_class(classes, "SolidQueue::Processes::ProcessPrunedError", &[], &[]);
    // solid_queue's queue API over the in-process queue (runtime/spinel/solid_queue_standin.rb).
    // Not over solid_queue's own models: an app that carries them has them registered already, and ships without the stand-in.
    if !classes.contains_key(&ClassId(Symbol::from("SolidQueue::Job"))) {
        let sq_queue = Ty::Class { id: ClassId(Symbol::from("SolidQueue::Queue")), args: vec![].into() };
        register_stdlib_class(classes, "SolidQueue::Queue", &[
            ("find_by_name", sq_queue.clone()),
            ("new", sq_queue),
        ], &[
            ("name", Ty::Str),
            ("clear", Ty::Int),
        ]);
        let sq_relation = Ty::Class { id: ClassId(Symbol::from("SolidQueue::Semaphore::Relation")), args: vec![].into() };
        register_stdlib_class(classes, "SolidQueue::Semaphore", &[("where", sq_relation)], &[]);
        register_stdlib_class(classes, "SolidQueue::Semaphore::Relation", &[], &[
            ("delete_all", Ty::Int),
            ("count", Ty::Int),
        ]);
    }

    // `ActiveSupport::Cache` — `expand_cache_key` and the bounded
    // `MemoryStore`, in runtime/spinel/active_support_cache.rb (the ruby
    // family and spinel). A cached value is whatever was written.
    {
        let state = classes.entry(ClassId(Symbol::from("ActiveSupport::IsolatedExecutionState"))).or_default();
        state.is_module = true;
        state.class_methods.insert(Symbol::from("[]"), Ty::Untyped);
        state.class_methods.insert(Symbol::from("[]="), Ty::Untyped);
        state.class_methods.insert(Symbol::from("delete"), Ty::Untyped);
        state.class_methods.insert(Symbol::from("key?"), Ty::Bool);
        state.class_methods.insert(Symbol::from("clear"), Ty::Nil);
        state.class_methods.insert(Symbol::from("state"), Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) });
    }
    {
        let notes = classes.entry(ClassId(Symbol::from("ActiveSupport::Notifications"))).or_default();
        notes.is_module = true;
        notes.class_methods.insert(Symbol::from("subscribe"), Ty::Untyped);
        notes.class_methods.insert(Symbol::from("monotonic_subscribe"), Ty::Untyped);
        notes.class_methods.insert(Symbol::from("unsubscribe"), Ty::Nil);
        notes.class_methods.insert(Symbol::from("instrument"), Ty::Untyped);
        notes.class_methods.insert(Symbol::from("subscribed"), Ty::Untyped);
    }
    // `Event#time` and `Event#end` are deliberately omitted: live Rails 8.1
    // returns monotonic Float seconds while runtime/ruby returns Time.
    register_stdlib_class(classes, "ActiveSupport::Notifications::Event", &[], &[
        ("name", Ty::Str),
        ("payload", Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) }),
        ("duration", Ty::Float),
        ("transaction_id", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
        ("cpu_time", Ty::Float),
        ("gc_time", Ty::Float),
    ]);
    register_stdlib_class(classes, "ActiveSupport::ConfigurationFile", &[
        ("parse", Ty::Untyped),
    ], &[]);
    // `config_for`'s Hash: Rails' own class, in the ruby family's overlay
    // (`ruby_overlay/runtime/active_support_ordered_options.rb`), and Spinel's Hash-holding one
    // (`runtime/spinel/ordered_options_spinel.rb`). A name no method answers is a key, read through `method_missing`.
    let ordered_options = Ty::Class { id: ClassId(Symbol::from("ActiveSupport::OrderedOptions")), args: vec![].into() };
    register_stdlib_class(classes, "ActiveSupport::Gzip", &[
        ("decompress", Ty::Str),
        ("compress", Ty::Str),
    ], &[]);
    // Not a `new` of its own: one returning this class would type a subclass's `new` as this class too.
    register_stdlib_class(classes, "ActiveSupport::OrderedOptions", &[], &[
        ("update", ordered_options.clone()),
        ("merge!", ordered_options),
        ("[]", Ty::Untyped),
        ("[]=", Ty::Untyped),
        ("keys", Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }),
        ("key?", Ty::Bool),
        ("fetch", Ty::Untyped),
        ("to_h", Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) }),
        ("empty?", Ty::Bool),
        ("dig", Ty::Untyped),
        ("method_missing", Ty::Untyped),
    ]);
    {
        let continuable = classes.entry(ClassId(Symbol::from("ActiveJob::Continuable"))).or_default();
        continuable.is_module = true;
        continuable.instance_methods.insert(Symbol::from("step"), Ty::Untyped);
    }
    register_stdlib_class(classes, "ActiveSupport::Cache", &[
        ("expand_cache_key", Ty::Str),
    ], &[]);
    let memory_store = Ty::Class { id: ClassId(Symbol::from("ActiveSupport::Cache::MemoryStore")), args: vec![].into() };
    register_stdlib_class(classes, "ActiveSupport::Cache::MemoryStore", &[
        ("new", memory_store),
    ], &[
        ("read", Ty::Untyped),
        ("write", Ty::Bool),
        ("fetch", Ty::Untyped),
        ("delete", Ty::Bool),
        ("exist?", Ty::Bool),
        ("clear", Ty::Untyped),
        ("cleanup", Ty::Nil),
        ("prune", Ty::Nil),
        ("read_multi", Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) }),
        ("write_multi", Ty::Bool),
    ]);
    // The name both stores answer to (`is_a?(ActiveSupport::Cache::Store)`), with what each of them and `Rails.cache` has.
    // Not `new`: Rails' is abstract, and the runtime has the name only (`project::apply_cache_store_name`).
    register_stdlib_class(classes, "ActiveSupport::Cache::Store", &[], &[
        ("read", Ty::Untyped),
        ("write", Ty::Untyped),
        ("fetch", Ty::Untyped),
        ("delete", Ty::Untyped),
        ("exist?", Ty::Bool),
        ("clear", Ty::Untyped),
        ("increment", Ty::Untyped),
    ]);
    let null_store = Ty::Class { id: ClassId(Symbol::from("ActiveSupport::Cache::NullStore")), args: vec![].into() };
    register_stdlib_class(classes, "ActiveSupport::Cache::NullStore", &[
        ("new", null_store),
    ], &[
        ("read", Ty::Nil),
        ("write", Ty::Bool),
        ("fetch", Ty::Untyped),
        ("delete", Ty::Bool),
        ("exist?", Ty::Bool),
        ("clear", Ty::Nil),
        ("read_str", Ty::Nil),
        ("write_str", Ty::Str),
        ("fetch_str", Ty::Str),
    ]);

    // `FileUtils` — a default gem / spinel's `packages/fileutils`.
    // `mkdir_p` answers the directories it was given; `cp` nil for one source
    // and the source Array for several (CRuby 4.0.5). Both checked against
    // CRuby and Spinel (tests/support/stdlib_rnp.rs).
    register_stdlib_class(classes, "FileUtils", &[
        ("mkdir_p", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }), ("makedirs", Ty::Untyped),
        ("cp", Ty::Union { variants: vec![Ty::Nil, Ty::Array { elem: std::sync::Arc::new(Ty::Str) }].into() }),
        ("rm_rf", Ty::Untyped), ("rm_f", Ty::Untyped),
        ("remove_entry", Ty::Nil), ("touch", Ty::Untyped),
    ], &[]);
    // `ActiveSupport::JSON` — Rails' coder, in `runtime/ruby/
    // active_support_ext.rb` (the ruby family and spinel). `encode`
    // answers the document; `decode` whatever the document holds.
    register_stdlib_class(classes, "ActiveSupport::JSON", &[("jsonable", Ty::Untyped), 
        ("encode", Ty::Str),
        ("encode_without_escape", Ty::Str),
        ("decode", Ty::Untyped),
        ("load", Ty::Untyped),
        ("dump", Ty::Str),
        ("time_json", Ty::Str),
        ("time_fragment", Ty::Str),
        ("written", Ty::Str),
    ], &[]);
    // Register the Rack::Utils calls backed by runtime/ruby/rack_utils.rb
    // (the rack gem on the Ruby family). A pair is [name, quality], and
    // the name is nil for an empty header part.
    let q_pair = Ty::Tuple {
        elems: vec![Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }, Ty::Float].into(),
    };
    let query_val = Ty::Union {
        variants: vec![
            Ty::Str,
            Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }) },
            Ty::Nil,
        ]
        .into(),
    };
    let parsed_query = Ty::Hash {
        key: std::sync::Arc::new(Ty::Str),
        value: std::sync::Arc::new(query_val),
    };
    let nested_query = Ty::Hash {
        key: std::sync::Arc::new(Ty::Str),
        value: std::sync::Arc::new(Ty::Untyped),
    };
    register_stdlib_class(classes, "Rack::Utils", &[
        ("status_code", Ty::Int),
        ("q_values", Ty::Array { elem: std::sync::Arc::new(q_pair) }),
        ("select_best_encoding", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
        ("unescape_path", Ty::Str),
        ("escape_html", Ty::Str),
        ("escape", Ty::Str),
        ("unescape", Ty::Str),
        ("parse_query", parsed_query),
        ("parse_nested_query", nested_query),
        ("build_query", Ty::Str),
        ("secure_compare", Ty::Bool),
    ], &[]);
    // `Rack::BodyProxy`, ported into `runtime/ruby/rack_body_proxy.rb` (the rack gem's own on the ruby family): the
    // body a middleware hands up, its block run once the server closes it.
    let proxy = Ty::Class { id: ClassId(Symbol::from("Rack::BodyProxy")), args: vec![].into() };
    register_stdlib_class(classes, "Rack::BodyProxy", &[("new", proxy.clone())], &[
        ("each", proxy),
        ("close", Ty::Nil),
        ("closed?", Ty::Bool),
    ]);
    // `Rack::Utils::HTTP_STATUS_CODES` — the status-code-to-reason-phrase
    // table every app can reach for (`Rack::Utils::HTTP_STATUS_CODES
    // [code]`, Mastodon's error-response helpers among them). A bare
    // constant read, not a method call, so it is modeled on
    // `ClassInfo.constants` rather than `class_methods`/
    // `instance_methods` — the one table `Const` resolution consults for
    // a gem's own constant (`analyze::body::compute`'s
    // `exact_modeled_class`), gated on `gem_boundary` the way an RBI's
    // constants are. Reusing that gate (rather than widening the gate
    // itself) keeps this additive: nothing before now ever set
    // `gem_boundary` on a hand-curated stdlib entry, and nothing here
    // subclasses `Rack::Utils`, so the ancestor-walk escape the flag
    // also controls (`send.rs`'s `via_undeclared`) never engages. Typed
    // as `Hash[Integer, String]` (not a `[]` method entry) so ordinary
    // Hash dispatch answers `[]` as nilable `Str` — exactly what Rack's
    // `Hash#[]` does for a code the table doesn't have. The table
    // itself is Rack's own (`lib/rack/utils.rb`), current as of Rack 3.
    {
        let info = classes.entry(ClassId(Symbol::from("Rack::Utils"))).or_default();
        info.gem_boundary = true;
        info.constants.insert(
            Symbol::from("HTTP_STATUS_CODES"),
            Ty::Hash { key: std::sync::Arc::new(Ty::Int), value: std::sync::Arc::new(Ty::Str) },
        );
    }
    // rack's `lib/rack/constants.rb`, the env keys and header names a gem's middleware reads
    // (message_bus's `env[Rack::RACK_SESSION_OPTIONS]`): rack's own on the ruby family, the port's
    // (`runtime/ruby/rack_utils.rb`) elsewhere, both Strings. On `ClassInfo.constants` behind `gem_boundary`, as
    // `Rack::Utils::HTTP_STATUS_CODES` is.
    {
        let info = classes.entry(ClassId(Symbol::from("Rack"))).or_default();
        info.gem_boundary = true;
        info.is_module = true;
        for name in ["HTTP_HOST", "HTTP_PORT", "HTTPS", "PATH_INFO", "REQUEST_METHOD", "REQUEST_PATH", "SCRIPT_NAME", "QUERY_STRING", "SERVER_PROTOCOL", "SERVER_NAME", "SERVER_PORT", "HTTP_COOKIE", "CACHE_CONTROL", "CONTENT_LENGTH", "CONTENT_TYPE", "ETAG", "EXPIRES", "SET_COOKIE", "TRANSFER_ENCODING", "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CONNECT", "LINK", "UNLINK", "TRACE", "RACK_VERSION", "RACK_TEMPFILES", "RACK_EARLY_HINTS", "RACK_ERRORS", "RACK_LOGGER", "RACK_INPUT", "RACK_SESSION", "RACK_SESSION_OPTIONS", "RACK_SHOWSTATUS_DETAIL", "RACK_URL_SCHEME", "RACK_HIJACK", "RACK_IS_HIJACK", "RACK_RECURSIVE_INCLUDE", "RACK_MULTIPART_BUFFER_SIZE", "RACK_MULTIPART_TEMPFILE_FACTORY", "RACK_RESPONSE_FINISHED", "RACK_PROTOCOL", "RACK_REQUEST_FORM_INPUT", "RACK_REQUEST_FORM_HASH", "RACK_REQUEST_FORM_PAIRS", "RACK_REQUEST_FORM_VARS", "RACK_REQUEST_FORM_ERROR", "RACK_REQUEST_COOKIE_HASH", "RACK_REQUEST_COOKIE_STRING", "RACK_REQUEST_QUERY_HASH", "RACK_REQUEST_QUERY_STRING", "RACK_METHODOVERRIDE_ORIGINAL_METHOD"] {
            info.constants.insert(Symbol::from(name), Ty::Str);
        }
    }
    let ipaddr_ty = Ty::Class { id: ClassId(Symbol::from("IPAddr")), args: vec![].into() };
    register_stdlib_class(classes, "IPAddr", &[], &[
        ("ipv4?", Ty::Bool), ("ipv6?", Ty::Bool), ("ipv4_mapped?", Ty::Bool),
        ("native", ipaddr_ty), ("family", Ty::Int),
        ("loopback?", Ty::Bool), ("private?", Ty::Bool), ("link_local?", Ty::Bool),
        ("to_s", Ty::Str),
        ("octets", Ty::Array { elem: std::sync::Arc::new(Ty::Int) }),
    ]);
    // `Surfguard` — basecamp/surfguard's SSRF address policy, ported
    // into `runtime/ruby/surfguard.rb`: the gem's five entry points and
    // the policy an app derives and passes as `policy:`.
    register_stdlib_class(classes, "Surfguard", &[
        ("resolve_public_ips", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
        ("blocked_address?", Ty::Bool),
        ("resolve_public_ip", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
        ("enforce_public_ip", Ty::Nil),
        ("resolvable_public_ip?", Ty::Bool),
    ], &[]);
    let surfguard_policy = || Ty::Class { id: ClassId(Symbol::from("Surfguard::Policy")), args: vec![].into() };
    register_stdlib_class(classes, "Surfguard::Policy", &[
        ("default", surfguard_policy()),
        ("iana_special_use", surfguard_policy()),
    ], &[
        ("iana_special_use", surfguard_policy()),
        ("deny", surfguard_policy()),
        ("iana_special_use?", Ty::Bool),
        ("denied?", Ty::Bool),
    ]);
    // `Concurrent` — concurrent-ruby's thread pools, barrier and Map, ported
    // into `runtime/spinel/concurrent.rb` (the ruby family runs the gem).
    // ONLY the surface the port implements, the IPAddr rule: campfire's
    // `WebPush::Pool` posts, shuts down, kills and waits on its two
    // pools, and its suite reads `completed_task_count`. `FixedThreadPool`
    // (and `SingleThreadExecutor`) is the same surface — it IS a `ThreadPoolExecutor` in the gem and
    // in the port — registered under its own name because the universal
    // `.new` yields `Class { id: <name> }` and the registry has no
    // subclass walk for stdlib entries.
    for pool in ["Concurrent::ThreadPoolExecutor", "Concurrent::FixedThreadPool", "Concurrent::SingleThreadExecutor"] {
        register_stdlib_class(classes, pool, &[], &[
            ("post", Ty::Bool),
            ("shutdown", Ty::Nil),
            ("kill", Ty::Nil),
            ("wait_for_termination", Ty::Bool),
            ("completed_task_count", Ty::Int),
            ("length", Ty::Int),
            ("queue_length", Ty::Int),
            ("max_length", Ty::Int),
            ("running?", Ty::Bool),
            ("shutdown?", Ty::Bool),
        ]);
    }
    register_stdlib_class(classes, "Concurrent::CyclicBarrier", &[], &[
        ("wait", Ty::Bool),
        ("parties", Ty::Int),
        ("number_waiting", Ty::Int),
    ]);
    let concurrent_map = Ty::Class { id: ClassId(Symbol::from("Concurrent::Map")), args: vec![].into() };
    register_stdlib_class(classes, "Concurrent::Map", &[], &[
        ("[]", Ty::Untyped),
        ("[]=", Ty::Untyped),
        ("key?", Ty::Bool),
        ("fetch", Ty::Untyped),
        ("compute", Ty::Untyped),
        ("compute_if_absent", Ty::Untyped),
        ("put_if_absent", Ty::Untyped),
        ("delete", Ty::Untyped),
        ("clear", concurrent_map.clone()),
        ("keys", Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }),
        ("values", Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }),
        ("each_value", concurrent_map.clone()),
        ("each_pair", concurrent_map),
    ]);
    register_stdlib_class(classes, "Concurrent::Semaphore", &[], &[
        ("available_permits", Ty::Int),
        ("acquire", Ty::Nil),
        ("try_acquire", Ty::Bool),
        ("release", Ty::Nil),
    ]);
    let concurrent_ivar = Ty::Class { id: ClassId(Symbol::from("Concurrent::IVar")), args: vec![].into() };
    register_stdlib_class(classes, "Concurrent::IVar", &[], &[
        ("complete?", Ty::Bool),
        ("fulfilled?", Ty::Bool),
        ("rejected?", Ty::Bool),
        ("set", Ty::Untyped),
        ("fail", Ty::Untyped),
        ("wait", concurrent_ivar),
        ("value", Ty::Untyped),
        ("value!", Ty::Untyped),
        ("reason", Ty::Untyped),
    ]);
    // An IVar, without the `set` and `fail` the gem keeps protected on it.
    let scheduled_task = Ty::Class { id: ClassId(Symbol::from("Concurrent::ScheduledTask")), args: vec![].into() };
    register_stdlib_class(classes, "Concurrent::ScheduledTask", &[("execute", scheduled_task.clone())], &[
        ("execute", scheduled_task.clone()),
        ("cancel", Ty::Bool),
        ("initial_delay", Ty::Float),
        ("unscheduled?", Ty::Bool),
        ("pending?", Ty::Bool),
        ("processing?", Ty::Bool),
        ("complete?", Ty::Bool),
        ("fulfilled?", Ty::Bool),
        ("rejected?", Ty::Bool),
        ("wait", scheduled_task),
        ("value", Ty::Untyped),
        ("value!", Ty::Untyped),
        ("reason", Ty::Untyped),
    ]);
    // `Net::HTTP` — a real client on BOTH lanes: CRuby's own stdlib, and
    // spinel's `packages/net` (HTTPS included, since the openssl package
    // landed). So there is nothing to port here, unlike IPAddr — only the
    // types, plus the `require "net/http"` that `project::BUNDLED` writes.
    //
    // ONLY THE SURFACE BOTH LANES IMPLEMENT IS REGISTERED. spinel's
    // client is a declared subset — no keep-alive, no proxy, no redirect
    // following, and no STREAMING body (`#request` with a block,
    // `#read_body` with a block) — so those names are deliberately absent
    // here even though CRuby has them. Registering them would make
    // `Opengraph::Fetch` type clean and fail at run time on spinel, which
    // is worse than the honest gap it currently reports. Same rule as
    // IPAddr: a call beyond the implemented surface stays a gap.
    let http_response = Ty::Class {
        id: ClassId(Symbol::from("Net::HTTPResponse")),
        args: vec![].into(),
    };
    let str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    register_stdlib_class(classes, "Net::HTTP", &[
        ("get", Ty::Str),
        ("get_response", http_response.clone()),
        ("post_form", http_response.clone()),
        ("start", Ty::Untyped),
    ], &[
        ("start", Ty::Untyped),
        // Writers answer the value assigned. `use_ssl=` really is a bool
        // (`uri.scheme == "https"`); the timeouts take whatever the app
        // hands them — campfire assigns an ActiveSupport::Duration — so
        // asserting Int there would be a narrower answer than the truth.
        ("use_ssl=", Ty::Bool),
        // TLS writers answer the supplied value, which can also be nil.
        ("verify_mode=", Ty::Untyped),
        ("verify_hostname=", Ty::Untyped),
        ("cert_store=", Ty::Untyped),
        ("open_timeout=", Ty::Untyped),
        ("read_timeout=", Ty::Untyped),
        ("use_ssl?", Ty::Bool), ("started?", Ty::Bool),
        ("address", Ty::Str), ("port", Ty::Int),
        ("finish", Ty::Nil),
        ("request", http_response.clone()),
        ("get", http_response.clone()),
        ("post", http_response.clone()),
    ]);
    // `Net::SMTP` — CRuby's net-smtp and spinel's `packages/net/net/smtp.rb` (a port of it), for ActionMailer's
    // `:smtp` delivery (runtime/ruby/action_mailer_delivery.rb). Only the non-block session it uses: `start` without a
    // block answers the session, `send_message` its response, the TLS and STARTTLS switches the context they keep
    // (nil to turn one off), and `default_ssl_context` the context Mail adjusts.
    let smtp = Ty::Class { id: ClassId(Symbol::from("Net::SMTP")), args: vec![].into() };
    let context = Ty::Class { id: ClassId(Symbol::from("OpenSSL::SSL::SSLContext")), args: vec![].into() };
    let kept = Ty::Union { variants: vec![context.clone(), Ty::Nil].into() };
    register_stdlib_class(classes, "Net::SMTP::Response", &[], &[("status", Ty::Str), ("string", Ty::Str), ("success?", Ty::Bool)]);
    register_stdlib_class(classes, "Net::SMTP", &[("default_ssl_context", context.clone())], &[
        ("start", smtp),
        ("send_message", Ty::Class { id: ClassId(Symbol::from("Net::SMTP::Response")), args: vec![].into() }),
        ("finish", Ty::Nil),
        ("disable_starttls", Ty::Nil),
        ("disable_tls", Ty::Nil),
        ("enable_tls", kept.clone()),
        ("enable_starttls", kept.clone()),
        ("enable_starttls_auto", kept),
        ("open_timeout=", Ty::Float),
        ("read_timeout=", Ty::Float),
        ("started?", Ty::Bool),
    ]);
    register_stdlib_class(classes, "OpenSSL::SSL::SSLContext", &[], &[("verify_mode=", Ty::Int), ("ca_path=", Ty::Str), ("ca_file=", Ty::Str)]);
    register_stdlib_class(classes, "Socket", &[("gethostname", Ty::Str)], &[]);
    // The EXCEPTION FAMILY. A `rescue => e` binds `e` as
    // `Class{StandardError}` (see `analyze::body`'s rescue arm) and a
    // `rescue Foo => e` binds the class named — and nothing registered
    // what any of them ANSWER, so the single most common thing anyone
    // does with a rescued exception, `e.message`, typed as a gap.
    //
    // It surfaced twice in one afternoon: once in a runtime file, where
    // `tests/runtime_src_integration.rs` refuses an untyped
    // sub-expression, and once in a gem façade whose whole job was to
    // report an exception. Registering the shape is cheaper than either
    // workaround, and it is the same shape for every member.
    //
    // The registry does no inheritance for stdlib classes, so each name
    // carries the surface — the same reason the `Net::HTTP::<verb>`
    // loop below repeats itself. The list is Ruby's own hierarchy under
    // `StandardError` plus `Exception` itself, which `rescue Exception`
    // names and campfire's `MessagesHelper` actually writes.
    // `cause` is the exception being handled when this one was raised, or
    // nil; `exception` answers the exception itself (`raise e` and
    // `e.exception("msg")` both go through it).
    let exception_surface = [
        ("message", Ty::Str),
        ("to_s", Ty::Str),
        ("full_message", Ty::Str),
        ("detailed_message", Ty::Str),
        ("inspect", Ty::Str),
        ("backtrace", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
        ("backtrace_locations", Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }),
        ("set_backtrace", Ty::Untyped),
        ("exception", Ty::Untyped),
        (
            "cause",
            Ty::Union {
                variants: vec![
                    Ty::Class { id: ClassId(Symbol::from("Exception")), args: vec![].into() },
                    Ty::Nil,
                ].into(),
            },
        ),
    ];
    for exc in [
        "Exception", "StandardError", "RuntimeError", "ArgumentError",
        "TypeError", "NameError", "NoMethodError", "IndexError",
        "KeyError", "RangeError", "IOError", "IO::TimeoutError", "NotImplementedError",
        "FrozenError", "ZeroDivisionError", "FloatDomainError", "StopIteration",
        "ThreadError", "ClosedQueueError", "RegexpError",
        // CRuby's bundled libraries and Spinel's uri/net/json packages
        // recognize these exception names; emitted requires load them.
        "URI::Error", "URI::InvalidURIError", "Net::OpenTimeout", "Net::ReadTimeout",
        "SocketError", "OpenSSL::OpenSSLError", "JSON::ParserError", "JSON::GeneratorError",
        // Campfire tip: `rescue SystemCallError` / `OpenSSL::SSL::SSLError`
        // on pooled web-push connections; `rescue Vips::Error` beside
        // ActiveStorage::PreviewError when drawing attachment variants.
        "SystemCallError", "OpenSSL::SSL::SSLError", "Vips::Error",
        // `Timeout.timeout` / `rescue Timeout::Error` — Campfire unfurl
        // deadline and TimeLimitedVideoPreviewer#capture.
        "Timeout::Error",
        // `rescue EOFError` around `readpartial` on a pipe or a pty.
        "EOFError",
        // `rescue LoadError` around an optional `require` (counter_culture's
        // after_commit_action fallback).
        "LoadError",
        // lobsters' `Sponge::OTHER_PEOPLES_PROBLEMS`, a class-body Array
        // of exception classes. zlib's and Encoding's are Ruby's own and
        // spinel's (`packages/zlib`, `lib/sp_exc.c`, `packages/net`).
        "Zlib::DataError", "Encoding::CompatibilityError", "Net::HTTPBadResponse",
        // `rescue EncodingError` around a zone file's text (tzinfo's ZoneinfoDataSource).
        "EncodingError",
        // `rescue SQLite3::Exception` — campfire's `ResponseCache` drops
        // its observer on any driver error (see `SQLite3::Database`).
        "SQLite3::Exception", "SQLite3::CantOpenException",
        "SQLite3::BusyException", "SQLite3::SQLException",
        // `rescue ArgumentError, RQRCodeCore::QRCodeRunTimeError` —
        // campfire's `QrCodeController#show` answers 400 for data too
        // long to encode. rqrcode_core's classes on the ruby family, the
        // spinel-rqrcode package's (same names, same raise) on spinel.
        "RQRCodeCore::QRCodeRunTimeError", "RQRCodeCore::QRCodeArgumentError",
        // A CarrierWave uploader's own processor raises `ProcessingError`, and an app rescues the rest: the package's on
        // spinel (`runtime/gems/carrierwave`), the only compiled tree that has them.
        "CarrierWave::UploadError", "CarrierWave::IntegrityError", "CarrierWave::ProcessingError",
        "CarrierWave::InvalidParameter", "CarrierWave::FormNotMultipart",
        // `rescue WebAuthn::Error` around a passkey registration or sign-in:
        // the webauthn gem's errors on the ruby family, the spinel-webauthn
        // package's (same names, same raises) on spinel.
        "WebAuthn::Error", "WebAuthn::VerificationError",
        "WebAuthn::ChallengeVerificationError", "WebAuthn::OriginVerificationError",
        "WebAuthn::RpIdVerificationError", "WebAuthn::TypeVerificationError",
        "WebAuthn::UserPresenceVerificationError", "WebAuthn::UserVerifiedVerificationError",
        "WebAuthn::SignatureVerificationError", "WebAuthn::SignCountVerificationError",
        "WebAuthn::AttestationStatementVerificationError",
        // `rescue CSV::MalformedCSVError` around `CSV.parse` (csv is loaded
        // by the emitted require, on Spinel by its csv package).
        "CSV::MalformedCSVError",
    ] {
        register_stdlib_class(classes, exc, &[], &exception_surface);
    }
    // Date's parsing error and `rescue Psych::Exception` around
    // `YAML.safe_load_file`, with the libraries' own ancestry so a rescue
    // of the base catches their subclasses.
    for (exc, parent) in [
        ("Date::Error", "ArgumentError"),
        ("Zlib::Error", "StandardError"),
        ("Psych::Exception", "RuntimeError"),
        ("Psych::SyntaxError", "Psych::Exception"),
        ("Psych::DisallowedClass", "Psych::Exception"),
        ("Psych::BadAlias", "Psych::Exception"),
        ("Psych::AliasesNotEnabled", "Psych::BadAlias"),
        ("Psych::AnchorNotDefined", "Psych::BadAlias"),
        // `rescue WeakRef::RefError` around a read of a collected referent.
        ("WeakRef::RefError", "StandardError"),
        // `open-uri` exception hierarchy (`require "open-uri"` on the Ruby family;
        // unavailable on Spinel and strict targets).
        ("OpenURI::HTTPError", "StandardError"),
        ("OpenURI::HTTPRedirect", "OpenURI::HTTPError"),
        ("OpenURI::TooManyRedirects", "OpenURI::HTTPError"),
        // (parented: a bare `rescue` must not catch these as it catches a StandardError)
        ("ScriptError", "Exception"),
        ("SyntaxError", "ScriptError"),
        ("SystemExit", "Exception"),
        ("SignalException", "Exception"),
        ("Interrupt", "SignalException"),
        ("NoMemoryError", "Exception"),
        ("SecurityError", "Exception"),
        ("SystemStackError", "Exception"),
        ("Encoding::UndefinedConversionError", "EncodingError"),
        ("Encoding::InvalidByteSequenceError", "EncodingError"),
        ("Encoding::ConverterNotFoundError", "EncodingError"),
        // `SQLite3::Database#authorizer=` raises this on `SQLITE_AUTH` (23).
        ("SQLite3::AuthorizationException", "SQLite3::Exception"),
        // rack 3.2's `Rack::Multipart` error classes (each includes `Rack::BadRequest`).
        // `Rack::Multipart::Error` is an alias of `BoundaryTooLongError`.
        ("Rack::Multipart::BoundaryTooLongError", "StandardError"),
        ("Rack::Multipart::Error", "StandardError"),
        ("Rack::Multipart::MultipartPartLimitError", "Errno::EMFILE"),
        ("Rack::Multipart::MultipartTotalPartLimitError", "StandardError"),
        // rack 3.2's `Rack::QueryParser` error classes (each includes `Rack::BadRequest`)
        // and Rack's standard `Rack::Utils::*` aliases. Registered as class entries rather
        // than `Rack::Utils.constants` so `rescue`, `is_a?` narrowing (`const_to_ty`), and
        // subclassing all resolve cleanly without redundant constant-table duplication.
        ("Rack::QueryParser::ParameterTypeError", "TypeError"),
        ("Rack::QueryParser::InvalidParameterError", "ArgumentError"),
        ("Rack::QueryParser::QueryLimitError", "RangeError"),
        ("Rack::QueryParser::ParamsTooDeepError", "Rack::QueryParser::QueryLimitError"),
        ("Rack::Utils::ParameterTypeError", "Rack::QueryParser::ParameterTypeError"),
        ("Rack::Utils::InvalidParameterError", "Rack::QueryParser::InvalidParameterError"),
        ("Rack::Utils::ParamsTooDeepError", "Rack::QueryParser::QueryLimitError"),
    ] {
        register_stdlib_class(classes, exc, &[], &exception_surface);
        classes.entry(ClassId(Symbol::from(exc))).or_default().parent =
            Some(ClassId(Symbol::from(parent)));
    }
    // `Rack::QueryParser` — class owning Rack 3's query-parser error hierarchy.
    // Kept with `is_module = false` (a class in Rack) and `gem_boundary = false`
    // (avoiding the `via_undeclared` subclass escape hatch); constructing or
    // subclassing it is refused in `diagnostics::query_parser_uses` and `send.rs`.
    classes.entry(ClassId(Symbol::from("Rack::QueryParser"))).or_default();
    // `Rack::BadRequest` — marker module included by Rack 3's multipart and
    // query-parser errors (`rescue Rack::BadRequest => error`).
    register_stdlib_class(classes, "Rack::BadRequest", &[], &exception_surface);
    classes.entry(ClassId(Symbol::from("Rack::BadRequest"))).or_default().is_module = true;
    {
        let multipart = classes.entry(ClassId(Symbol::from("Rack::Multipart"))).or_default();
        multipart.is_module = true;
        multipart.gem_boundary = true;
        multipart.constants.insert(
            Symbol::from("Error"),
            Ty::Class {
                id: ClassId(Symbol::from("Rack::Multipart::BoundaryTooLongError")),
                args: vec![].into(),
            },
        );
    }
    for exc in [
        "Rack::Multipart::Error",
        "Rack::Multipart::BoundaryTooLongError",
        "Rack::Multipart::MultipartPartLimitError",
        "Rack::Multipart::MultipartTotalPartLimitError",
        "Rack::QueryParser::ParameterTypeError",
        "Rack::QueryParser::InvalidParameterError",
        "Rack::QueryParser::QueryLimitError",
        "Rack::QueryParser::ParamsTooDeepError",
        "Rack::Utils::ParameterTypeError",
        "Rack::Utils::InvalidParameterError",
        "Rack::Utils::ParamsTooDeepError",
    ] {
        classes
            .entry(ClassId(Symbol::from(exc)))
            .or_default()
            .includes
            .push(ClassId(Symbol::from("Rack::BadRequest")));
    }
    register_stdlib_class(classes, "SystemExit", &[], &[("status", Ty::Int), ("success?", Ty::Bool)]);
    register_stdlib_class(classes, "SignalException", &[], &[("signo", Ty::Int), ("signm", Ty::Str)]);
    register_stdlib_class(classes, "OpenURI::HTTPError", &[], &[("io", Ty::Untyped)]);
    register_stdlib_class(classes, "OpenURI::HTTPRedirect", &[], &[("io", Ty::Untyped), ("uri", Ty::Untyped)]);
    register_stdlib_class(classes, "OpenURI::TooManyRedirects", &[], &[("io", Ty::Untyped)]);
    // ECError aliases PKeyError; source may reopen either spelling with different returns.
    let gradual_errors: Vec<_> = exception_surface.iter().map(|(name, _)| (*name, Ty::Untyped)).collect();
    for (exc, parent) in [
        ("OpenSSL::PKey::PKeyError", "OpenSSL::OpenSSLError"),
        ("OpenSSL::PKey::ECError", "OpenSSL::PKey::PKeyError"),
        ("OpenSSL::PKey::EC::Point::Error", "OpenSSL::OpenSSLError"),
        ("OpenSSL::HMACError", "OpenSSL::OpenSSLError"),
        ("OpenSSL::Digest::DigestError", "OpenSSL::OpenSSLError"),
        ("OpenSSL::KDF::KDFError", "OpenSSL::OpenSSLError"),
        ("OpenSSL::Cipher::CipherError", "OpenSSL::OpenSSLError"),
        ("OpenSSL::Cipher::AuthTagError", "OpenSSL::Cipher::CipherError"),
    ] {
        let surface = if matches!(exc, "OpenSSL::PKey::PKeyError" | "OpenSSL::PKey::ECError") { gradual_errors.as_slice() } else { &[] };
        register_stdlib_class(classes, exc, &[], surface);
        classes.entry(ClassId(Symbol::from(exc))).or_default().parent = Some(ClassId(Symbol::from(parent)));
    }
    // Exception owners preserve their runtime ancestry, without claiming a
    // constructor implementation. The body typer refuses that missing API.
    classes.entry(ClassId(Symbol::from("ActiveStorage::Transformers"))).or_default().is_module = true;
    classes.entry(ClassId(Symbol::from("ActiveStorage::Transformers::Transformer"))).or_default();
    register_stdlib_class(classes, "ActiveStorage::Analyzer", &[("accept?", Ty::Bool)], &[]);
    register_stdlib_class(classes, "ActiveStorage::Analyzer::NullAnalyzer", &[("accept?", Ty::Bool)], &[]);
    for (owner, parent) in [
        ("ActiveStorage::Analyzer::NullAnalyzer", "ActiveStorage::Analyzer"),
        ("ActiveStorage::Transformers::ImageProcessingTransformer", "ActiveStorage::Transformers::Transformer"),
        ("ActiveStorage::Service::GCSService", "ActiveStorage::Service"),
    ] {
        classes.entry(ClassId(Symbol::from(owner))).or_default().parent = Some(ClassId(Symbol::from(parent)));
    }
    // Rails 8.1's Active Storage errors (including InvalidKeyError in
    // 8.1.4): errors.rb, preview.rb, service/gcs_service.rb and
    // transformers/image_processing_transformer.rb. Register the same
    // Exception surface as the other library errors, with Rails' parents
    // so rescue bindings and is_a? narrowing retain their methods.
    for (exc, parent) in [
        ("ActiveStorage::Error", "StandardError"),
        ("ActiveStorage::InvariableError", "ActiveStorage::Error"),
        ("ActiveStorage::UnpreviewableError", "ActiveStorage::Error"),
        ("ActiveStorage::UnrepresentableError", "ActiveStorage::Error"),
        ("ActiveStorage::IntegrityError", "ActiveStorage::Error"),
        ("ActiveStorage::FileNotFoundError", "ActiveStorage::Error"),
        ("ActiveStorage::PreviewError", "ActiveStorage::Error"),
        ("ActiveStorage::InvalidKeyError", "ActiveStorage::Error"),
        ("ActiveStorage::Preview::UnprocessedError", "StandardError"),
        ("ActiveStorage::Service::GCSService::MetadataServerError", "ActiveStorage::Error"),
        ("ActiveStorage::Service::GCSService::MetadataServerNotFoundError", "ActiveStorage::Error"),
        ("ActiveStorage::Transformers::ImageProcessingTransformer::UnsupportedImageProcessingMethod", "StandardError"),
        ("ActiveStorage::Transformers::ImageProcessingTransformer::UnsupportedImageProcessingArgument", "StandardError"),
    ] {
        register_stdlib_class(classes, exc, &[], &exception_surface);
        classes.entry(ClassId(Symbol::from(exc))).or_default().parent =
            Some(ClassId(Symbol::from(parent)));
    }
    // `Arel::Visitors::UnsupportedVisitError` (`arel_predicates.rb` on the
    // Ruby/JRuby overlay): inherits directly from `StandardError` in Rails
    // (not `Arel::ArelError`), raised when `InfixOperation#to_sql` visits an
    // unsupported scalar operand.
    classes.entry(ClassId(Symbol::from("Arel::Visitors"))).or_default().is_module = true;
    register_stdlib_class(
        classes,
        "Arel::Visitors::UnsupportedVisitError",
        &[],
        &exception_surface,
    );
    classes
        .entry(ClassId(Symbol::from("Arel::Visitors::UnsupportedVisitError")))
        .or_default()
        .parent = Some(ClassId(Symbol::from("StandardError")));
    // `rescue Errno::ENOENT` / `Errno::EIO`: every Errno class that both
    // CRuby (on every POSIX platform) and Spinel's runtime define. The
    // lookup is by exact name, so the family is registered whole.
    register_stdlib_class(classes, "Errno", &[], &[]);
    for name in ERRNO_CLASSES {
        register_stdlib_class(classes, &format!("Errno::{name}"), &[], &exception_surface);
    }
    for (exc, extra) in [
        ("ActiveRecord::ActiveRecordError", None),
        ("ActiveRecord::StatementInvalid", None),
        ("ActiveRecord::WrappedDatabaseException", None),
        ("ActiveRecord::InvalidForeignKey", None),
        ("ActiveRecord::NotNullViolation", None),
        ("ActiveRecord::CheckViolation", None),
        ("ActiveRecord::ExclusionViolation", None),
        ("ActiveRecord::RangeError", None),
        ("ActiveRecord::TransactionRollbackError", None),
        ("ActiveRecord::SerializationFailure", None),
        ("ActiveRecord::Deadlocked", None),
        ("ActiveRecord::QueryAborted", None),
        ("ActiveRecord::LockWaitTimeout", None),
        ("ActiveRecord::StatementTimeout", None),
        ("ActiveRecord::QueryCanceled", None),
        ("ActiveRecord::ReadOnlyError", None),
        ("ActiveRecord::RecordNotFound", None),
        ("ActiveRecord::RecordNotUnique", None),
        ("ActiveRecord::ValueTooLong", None),
        ("ActiveRecord::SoleRecordExceeded", None),
        // Not `ActiveRecord::Base`: no instance surface is registered there, so `e.record.errors` would still fail.
        ("ActiveModel::UnknownAttributeError", Some(("attribute", Ty::Str))),
        ("ActiveModel::StrictValidationFailed", None),
        ("ActiveRecord::RecordInvalid", Some(("record", Ty::Untyped))),
        ("ActiveRecord::RecordNotSaved", Some(("record", Ty::Untyped))),
        ("ActiveRecord::RecordNotDestroyed", Some(("record", Ty::Untyped))),
        ("ActiveRecord::StaleObjectError", Some(("record", Ty::Untyped))),
        ("ActiveRecord::ReadOnlyRecord", None),
        ("ActiveRecord::ReadonlyAttributeError", None),
        ("ActiveRecord::DeleteRestrictionError", None),
        ("ActiveRecord::IrreversibleMigration", None),
        ("ActiveRecord::ConnectionNotEstablished", None),
        ("ActiveRecord::ConnectionFailed", None),
        ("ActiveRecord::ConnectionTimeoutError", None),
        ("ActiveRecord::NoDatabaseError", None),
        ("ActiveRecord::Encryption::Errors::Base", None),
        ("ActiveRecord::Encryption::Errors::Decryption", None),
        ("ActiveRecord::Encryption::Errors::Configuration", None),
        ("ActiveRecord::Encryption::Errors::EncryptedContentIntegrity", None),
        ("ActiveRecord::Encryption::Errors::KeyProvider", None),
        ("ActiveJob::EnqueueError", None),
        // Names overlap `project::RUBY_FAMILY_RUNTIME_CONSTANTS` (emit
        // ledger). Keep extras here — inference needs the readers.
        ("ActionController::ParameterMissing", Some(("param", Ty::Str))),
        ("ActionController::UnpermittedParameters", None),
        ("ActionController::UnfilteredParameters", None),
        ("ActionController::UnknownFormat", None),
        ("ActionController::BadRequest", None),
        ("ActionController::Redirecting::UnsafeRedirectError", None),
        ("ActionController::Redirecting::OpenRedirectError", None),
        ("ActionController::Redirecting::PathRelativeRedirectError", None),
        ("ActionController::InvalidAuthenticityToken", None),
        ("ActionController::InvalidCrossOriginRequest", None),
        ("ActionController::RoutingError", Some(("failures", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }))),
        ("ActionDispatch::ParamError", None),
        ("AbstractController::ActionNotFound", None),
        ("ActionView::Template::Error", None),
        ("Regexp::TimeoutError", None),
        ("JSON::JSONError", None),
    ] {
        let mut methods = exception_surface.to_vec();
        methods.extend(extra);
        let methods: Vec<(&str, Ty)> = methods;
        register_stdlib_class(classes, exc, &[], &methods);
    }
    let unknown_attribute = classes.entry(ClassId(Symbol::from("ActiveModel::UnknownAttributeError"))).or_default();
    unknown_attribute.parent = Some(ClassId(Symbol::from("NoMethodError")));
    unknown_attribute.instance_methods.insert(Symbol::from("record"), Ty::Untyped);
    // A partial `select`'s left-out column, raised by its generated reader.
    register_stdlib_class(classes, "ActiveModel::MissingAttributeError", &[], &exception_surface);
    classes.entry(ClassId(Symbol::from("ActiveModel::MissingAttributeError"))).or_default().parent =
        Some(ClassId(Symbol::from("NoMethodError")));
    register_stdlib_class(classes, "ActiveRecord::StaleObjectError", &[], &[("attempted_action", Ty::Untyped)]);
    classes.entry(ClassId(Symbol::from("ActiveRecord::StaleObjectError"))).or_default().parent =
        Some(ClassId(Symbol::from("ActiveRecord::ActiveRecordError")));
    for sub in [
        "ActiveRecord::Encryption::Errors::Decryption",
        "ActiveRecord::Encryption::Errors::Configuration",
        "ActiveRecord::Encryption::Errors::EncryptedContentIntegrity",
        "ActiveRecord::Encryption::Errors::KeyProvider",
    ] {
        classes.entry(ClassId(Symbol::from(sub))).or_default().parent =
            Some(ClassId(Symbol::from("ActiveRecord::Encryption::Errors::Base")));
    }
    let ar_enc_config = Ty::Class {
        id: ClassId(Symbol::from("ActiveRecord::Encryption::Config")),
        args: vec![].into(),
    };
    let enc_str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    register_stdlib_class(classes, "ActiveRecord::Encryption::Config", &[], &[
        ("primary_key", Ty::Untyped),
        ("primary_key=", Ty::Untyped),
        ("deterministic_key", Ty::Untyped),
        ("deterministic_key=", Ty::Untyped),
        ("key_derivation_salt", enc_str_or_nil.clone()),
        ("key_derivation_salt=", enc_str_or_nil.clone()),
        ("support_unencrypted_data", Ty::Bool),
        ("support_unencrypted_data=", Ty::Bool),
        ("extend_queries", Ty::Bool),
        ("extend_queries=", Ty::Bool),
        ("compress", Ty::Bool),
        ("compress=", Ty::Bool),
        ("compression_threshold", Ty::Int),
        ("compression_threshold=", Ty::Int),
        ("[]", Ty::Untyped),
        ("[]=", Ty::Untyped),
    ]);
    register_stdlib_class(classes, "ActiveRecord::Encryption", &[
        ("config", ar_enc_config),
        ("configure", Ty::Nil),
        ("reset_config!", Ty::Nil),
        ("encrypt_column", enc_str_or_nil.clone()),
        ("decrypt_column", enc_str_or_nil),
    ], &[]);
    // `Associations::Preloader#call` — the ruby-family class in
    // preloading.rb. A two-keyword call is rewritten before it runs.
    register_stdlib_class(classes, "ActiveRecord::Associations::Preloader", &[], &[
        ("call", Ty::Nil),
    ]);
    // `ActiveModel::Type::Boolean.new.cast(v)`: nil for a blank value, else the boolean.
    // `ActiveSupport::TimeZone` is `runtime/ruby/active_support_ext.rb`'s port; `[]` is typed in dispatch, by its argument.
    {
        let zone = || Ty::Class { id: ClassId(Symbol::from("ActiveSupport::TimeZone")), args: vec![].into() };
        let tzinfo = || Ty::Class { id: ClassId(Symbol::from("ActiveSupport::TimeZoneInfo")), args: vec![].into() };
        register_stdlib_class(classes, "ActiveSupport::TimeZone", &[
            ("all", Ty::Array { elem: std::sync::Arc::new(zone()) }),
            ("lookup", Ty::Union { variants: vec![zone(), Ty::Nil].into() }),
        ], &[
            ("name", Ty::Str), ("utc_offset", Ty::Int), ("formatted_offset", Ty::Str),
            ("to_s", Ty::Str), ("now", Ty::Time), ("today", Ty::Date), ("yesterday", Ty::Date),
            ("tomorrow", Ty::Date), ("iso8601", Ty::Time), ("tzinfo", tzinfo()),
        ]);
        // Only `name`/`identifier` of TZInfo::Timezone: the runtime's
        // `ActiveSupport::TimeZoneInfo` answers nothing else.
        register_stdlib_class(classes, "ActiveSupport::TimeZoneInfo", &[], &[
            ("name", Ty::Str), ("identifier", Ty::Str),
        ]);
    }
    // A gem's own deprecator, `runtime/ruby/active_support_ext.rb`'s port: only what that class defines.
    register_stdlib_class(classes, "ActiveSupport::Deprecation", &[], &[
        ("warn", Ty::Nil), ("deprecation_horizon", Ty::Str), ("gem_name", Ty::Str),
        ("silenced", Ty::Bool), ("silenced=", Ty::Bool),
    ]);
    register_stdlib_class(classes, "ActiveSupport::Deprecation::DeprecatedConstantAccessor", &[], &[]);
    // `runtime/ruby/action_controller/metal.rb`: the modules a Metal subclass includes back, which Base already holds.
    for module in ["ActionController::UrlFor", "ActionController::Redirecting", "AbstractController::Callbacks", "ActionView::Rendering"] {
        register_stdlib_class(classes, module, &[], &[]);
    }
    // `runtime/ruby/action_dispatch/route_set.rb`: `main_app` is the app's routes.
    let route_helpers = Ty::Class {
        id: ClassId(Symbol::from("Class")),
        args: vec![Ty::Class { id: ClassId(Symbol::from("RouteHelpers")), args: vec![].into() }].into(),
    };
    register_stdlib_class(classes, "ActionDispatch::Routing::MountedHelpers", &[], &[("main_app", route_helpers)]);
    register_stdlib_class(classes, "ActionDispatch::Routing::RouteSet", &[("finalize_app!", Ty::Nil)], &[("finalize!", Ty::Nil)]);
    register_stdlib_class(classes, crate::analyze::indifferent::CLASS, &[], &[]);
    // Not answered here beyond `new`: the dispatch arm for `ActiveSupport::StringInquirer` types its predicates and String surface.
    register_stdlib_class(classes, "ActiveSupport::StringInquirer", &[("new", Ty::Str)], &[]);
    register_stdlib_class(
        classes,
        "ActiveSupport::EnvironmentInquirer",
        &[("new", Ty::Class { id: ClassId(Symbol::from("ActiveSupport::StringInquirer")), args: vec![].into() })],
        &[("local?", Ty::Bool)],
    );
    for name in ["ActiveModel::Type::String", "ActiveRecord::Type::String"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
            ("deserialize", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
        ]);
    }
    // What `Model.type_for_attribute(name)` answers on the ruby family: the column's type name, nil for no column.
    // Not a String for `serialize`: a column without a JSON coder answers the value it was given.
    register_stdlib_class(classes, "ActiveRecord::Type::Value", &[], &[
        ("type", Ty::Union { variants: vec![Ty::Sym, Ty::Nil].into() }),
        ("serialize", Ty::Untyped),
        ("cast", Ty::Untyped),
        ("deserialize", Ty::Untyped),
    ]);
    register_stdlib_class(classes, "ActiveModel::Type::Value", &[], &[
        ("cast", Ty::Untyped),
        ("deserialize", Ty::Untyped),
    ]);
    register_stdlib_class(classes, "ActiveModel::Type", &[
        ("lookup", Ty::Class { id: ClassId(Symbol::from("ActiveModel::Type::Value")), args: vec![].into() }),
    ], &[]);
    for name in ["ActiveModel::Type::Integer", "ActiveRecord::Type::Integer"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
            ("deserialize", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ]);
    }
    for name in ["ActiveModel::Type::Float", "ActiveRecord::Type::Float"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Union { variants: vec![Ty::Float, Ty::Nil].into() }),
            ("deserialize", Ty::Union { variants: vec![Ty::Float, Ty::Nil].into() }),
        ]);
    }
    for name in ["ActiveModel::Type::Decimal", "ActiveRecord::Type::Decimal"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Untyped),
            ("deserialize", Ty::Untyped),
        ]);
    }
    for name in ["ActiveModel::Type::Date", "ActiveRecord::Type::Date"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Untyped),
            ("deserialize", Ty::Untyped),
        ]);
    }
    for name in ["ActiveModel::Type::DateTime", "ActiveRecord::Type::DateTime"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() }),
            ("deserialize", Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() }),
        ]);
    }
    for name in ["ActiveModel::Type::Boolean", "ActiveRecord::Type::Boolean"] {
        register_stdlib_class(classes, name, &[], &[
            ("cast", Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() }),
            ("deserialize", Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() }),
        ]);
    }
    // Not a typed store: `[]` and thread_variable_* hold whatever the
    // caller put there, so their results are gradual.
    // `new` / `pass` / `kill` / `join` — `runtime/ruby/timeout.rb`'s wall-clock
    // port (Spinel lane) starts a worker and kills it past the deadline.
    let thread = Ty::Class { id: ClassId(Symbol::from("Thread")), args: vec![].into() };
    register_stdlib_class(classes, "Thread", &[
        ("current", thread.clone()),
        ("new", thread.clone()),
        ("pass", Ty::Nil),
    ], &[
        ("[]", Ty::Untyped),
        ("[]=", Ty::Untyped),
        ("thread_variable_get", Ty::Untyped),
        ("thread_variable_set", Ty::Untyped),
        ("kill", thread.clone()),
        ("join", thread.clone()),
    ]);
    // The spinel `csv` package's writer surface: `CSV.generate { |csv| csv << row }` answers the accumulated String.
    let csv = Ty::Class { id: ClassId(Symbol::from("CSV")), args: vec![].into() };
    register_stdlib_class(classes, "CSV", &[("generate", Ty::Str), ("generate_line", Ty::Str)], &[
        ("<<", csv.clone()),
        ("add_row", csv.clone()),
        ("string", Ty::Str),
    ]);
    let csv_row = Ty::Class { id: ClassId(Symbol::from("CSV::Row")), args: vec![].into() };
    let untyped_or_nil = Ty::Union { variants: vec![Ty::Untyped, Ty::Nil].into() };
    register_stdlib_class(classes, "CSV::Row", &[("new", csv_row.clone())], &[
        // With a block, the receiver (`BodyTyper::dispatch_on`); an Enumerator without.
        ("each", Ty::Untyped),
        ("each_pair", Ty::Untyped),
        ("[]", untyped_or_nil.clone()),
        ("[]=", Ty::Untyped),
        ("fetch", Ty::Untyped),
        ("field", untyped_or_nil.clone()),
        ("fields", Ty::Array { elem: std::sync::Arc::new(untyped_or_nil.clone()) }),
        ("headers", Ty::Array { elem: std::sync::Arc::new(untyped_or_nil.clone()) }),
        ("header?", Ty::Bool),
        ("field?", Ty::Bool),
        ("key?", Ty::Bool),
        ("include?", Ty::Bool),
        ("empty?", Ty::Bool),
        ("length", Ty::Int),
        ("size", Ty::Int),
        ("to_a", untyped_arr()),
        ("to_h", Ty::Hash { key: std::sync::Arc::new(untyped_or_nil.clone()), value: std::sync::Arc::new(untyped_or_nil.clone()) }),
        ("to_hash", Ty::Hash { key: std::sync::Arc::new(untyped_or_nil.clone()), value: std::sync::Arc::new(untyped_or_nil) }),
        ("to_s", Ty::Str),
        ("to_csv", Ty::Str),
        ("<<", csv_row),
    ]);
    // What `CSV.parse` answers under `headers:`. Not its column modes (`by_col`), in which `each` and `[]` answer columns.
    let csv_table = Ty::Class { id: ClassId(Symbol::from("CSV::Table")), args: vec![].into() };
    register_stdlib_class(classes, "CSV::Table", &[], &[
        ("each", Ty::Untyped),
        ("headers", Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }),
        ("[]", Ty::Untyped),
        ("size", Ty::Int),
        ("length", Ty::Int),
        ("empty?", Ty::Bool),
        ("to_a", untyped_arr()),
        ("to_s", Ty::Str),
        ("to_csv", Ty::Str),
        ("<<", csv_table),
    ]);
    // The response. `code` is a String here as it is in CRuby ("200",
    // not 200) — campfire compares `response.code == "200"`, which folds
    // to a constant false against an Int.
    register_stdlib_class(classes, "Net::HTTPResponse", &[], &[
        ("code", Ty::Str), ("body", Ty::Str), ("message", Ty::Str),
        ("http_version", Ty::Str),
        ("content_type", str_or_nil.clone()),
        ("[]", str_or_nil.clone()),
        ("key?", Ty::Bool),
    ]);
    // The request family. CRuby builds these as `Net::HTTP::Post.new(…)`
    // and the surface lives on a shared parent; the registry does no
    // inheritance for stdlib classes, so each verb carries it.
    // `Patch` is in CRuby's net/http and Spinel's packages/net (same
    // request-family surface as Put). Jumpstart Pro's ApplicationClient
    // and every JSON API client that mirrors Rails' patch routes name it.
    for verb in ["Get", "Post", "Put", "Patch", "Delete", "Head"] {
        register_stdlib_class(classes, &format!("Net::HTTP::{verb}"), &[], &[
            ("body=", Ty::Str), ("body", Ty::Str),
            ("[]=", Ty::Str), ("[]", str_or_nil.clone()),
            ("content_type=", Ty::Str),
            ("set_form_data", Ty::Str),
            ("method", Ty::Str), ("path", Ty::Str),
        ]);
    }
    // HTTP exceptions and their protocol bases are native class values.
    register_stdlib_class(classes, "Net::ProtocolError", &[], &exception_surface);
    for (exc, parent) in [
        ("Net::WriteTimeout", "Timeout::Error"),
        ("Net::HTTPHeaderSyntaxError", "StandardError"),
        ("Net::HTTPError", "Net::ProtocolError"),
        ("Net::HTTPRetriableError", "Net::ProtoRetriableError"),
        ("Net::HTTPClientException", "Net::ProtoServerError"),
        ("Net::HTTPFatalError", "Net::ProtoFatalError"),
        ("Net::SMTPError", "Net::ProtocolError"),
        ("Net::SMTPAuthenticationError", "Net::ProtoAuthError"),
        ("Net::SMTPServerBusy", "Net::ProtoServerError"),
        ("Net::SMTPSyntaxError", "Net::ProtoSyntaxError"),
        ("Net::SMTPFatalError", "Net::ProtoFatalError"),
        ("Net::SMTPUnknownError", "Net::ProtoUnknownError"),
        ("Net::SMTPUnsupportedCommand", "Net::ProtocolError"),
        ("Net::ProtoAuthError", "Net::ProtocolError"),
        ("Net::ProtoCommandError", "Net::ProtocolError"),
        ("Net::ProtoFatalError", "Net::ProtocolError"),
        ("Net::ProtoServerError", "Net::ProtocolError"),
        ("Net::ProtoSyntaxError", "Net::ProtocolError"),
        ("Net::ProtoUnknownError", "Net::ProtocolError"),
        ("Net::ProtoRetriableError", "Net::ProtocolError"),
    ] {
        register_stdlib_class(classes, exc, &[], &[]);
        classes.entry(ClassId(Symbol::from(exc))).or_default().parent = Some(ClassId(Symbol::from(parent)));
    }
    // `Mime::Type` — the class `runtime/ruby/mime.rb` ports from
    // actionpack. `lookup` is deliberately NON-nilable: upstream answers
    // a Type for any well-formed string (symbol nil when unregistered)
    // and raises for the rest, which is what makes
    // `if t = Mime::Type.lookup(ct)` a safe guard in app code. Giving it
    // a `| Nil` arm here would be a lie the type system can act on.
    let mime_type = Ty::Class { id: ClassId(Symbol::from("Mime::Type")), args: vec![].into() };
    register_stdlib_class(classes, "Mime::Type", &[
        ("lookup", mime_type.clone()),
        ("lookup_by_extension", Ty::Union {
            variants: vec![mime_type.clone(), Ty::Nil].into(),
        }),
        ("valid?", Ty::Bool),
    ], &[
        ("symbol", Ty::Union { variants: vec![Ty::Sym, Ty::Nil].into() }),
        ("to_sym", Ty::Union { variants: vec![Ty::Sym, Ty::Nil].into() }),
        ("to_s", Ty::Str), ("to_str", Ty::Str), ("inspect", Ty::Str),
        ("ref", Ty::Union { variants: vec![Ty::Sym, Ty::Str].into() }),
        ("hash", Ty::Int), ("==", Ty::Bool), ("eql?", Ty::Bool),
        ("all?", Ty::Bool),
    ]);
    // `html?`, `json?`, …: one predicate per registered symbol, as `runtime/ruby/mime.rb` spells them out.
    for format in MIME_PREDICATES {
        classes.entry(ClassId(Symbol::from("Mime::Type"))).or_default().instance_methods.insert(Symbol::from(format!("{format}?")), Ty::Bool);
    }
    register_stdlib_class(classes, "Mime::AllType", &[], &[]);
    classes
        .entry(ClassId(Symbol::from("Mime::AllType")))
        .or_default()
        .parent = Some(ClassId(Symbol::from("Mime::Type")));
    register_stdlib_class(
        classes,
        "Mime",
        &[(
            "[]",
            Ty::Union {
                variants: vec![mime_type.clone(), Ty::Nil].into(),
            },
        )],
        &[],
    );
    classes
        .entry(ClassId(Symbol::from("Mime")))
        .or_default()
        .is_module = true;
    // `URI.parse` can return scheme-specific classes beyond HTTP/HTTPS;
    // keep it gradual while class guards recover the readers below.
    register_stdlib_class(classes, "URI", &[
        ("parse", Ty::Untyped), ("join", Ty::Untyped),
        ("escape", Ty::Str), ("unescape", Ty::Str),
        ("encode_www_form", Ty::Str), ("decode_www_form", Ty::Untyped),
    ], &[]);
    for parser in ["URI::RFC2396_Parser", "URI::RFC3986_Parser"] {
        register_stdlib_class(classes, parser, &[], &[
            ("escape", Ty::Str), ("unescape", Ty::Str),
            ("make_regexp", Ty::Class { id: ClassId(Symbol::from("Regexp")), args: vec![].into() }),
        ]);
    }
    // What the runtime's module defines; nil for nil.
    let number_text = || Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    register_stdlib_class(classes, "ActiveSupport::NumberHelper", &[
        ("number_to_delimited", number_text()), ("number_to_currency", number_text()),
        ("number_to_percentage", number_text()), ("number_to_phone", number_text()),
        ("number_to_rounded", number_text()), ("number_to_human", number_text()),
        ("number_to_human_size", number_text()),
    ], &[]);
    // `extract` answers the URLs found in a string, as Strings; the block form is typed in
    // `body/send.rs`. RFC3986_Parser's `extract` is an obsolete shim over this one, so it is left out.
    classes.entry(ClassId(Symbol::from("URI::RFC2396_Parser"))).or_default().instance_methods
        .insert(Symbol::from("extract"), Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    // A guard narrows the gradual parse result to this ancestry, and `URI(x)` (Kernel#URI) answers it. Every
    // component can be nil: relative/opaque URIs omit components, and public writers can clear even HTTP's
    // default port and path. Only readers spinel's `packages/uri` defines too are listed, so a typed call has a
    // runtime behind it on every lane that accepts it.
    let uri_string = || Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let uri_int = || Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };
    register_stdlib_class(classes, "URI::Generic", &[], &[
        ("scheme", uri_string()), ("host", uri_string()), ("hostname", uri_string()),
        ("port", uri_int()), ("default_port", uri_int()),
        ("path", uri_string()), ("query", uri_string()), ("fragment", uri_string()),
        ("userinfo", uri_string()), ("user", uri_string()), ("password", uri_string()),
        ("to_s", Ty::Str), ("==", Ty::Bool),
    ]);
    register_stdlib_class(classes, "URI::HTTP", &[], &[("request_uri", uri_string())]);
    register_stdlib_class(classes, "URI::HTTPS", &[], &[]);
    for (owner, parent) in [("URI::HTTP", "URI::Generic"), ("URI::HTTPS", "URI::HTTP")] {
        classes.entry(ClassId(Symbol::from(owner))).or_default().parent = Some(ClassId(Symbol::from(parent)));
    }
    // `res.is_a?(Net::HTTPSuccess)` — lobsters' Github; spinel's
    // `packages/net` defines the same response family.
    for response in [
        "Net::HTTPInformation",
        "Net::HTTPSuccess",
        "Net::HTTPOK",
        "Net::HTTPCreated",
        "Net::HTTPAccepted",
        "Net::HTTPNoContent",
        "Net::HTTPPartialContent",
        "Net::HTTPRedirection",
        "Net::HTTPMovedPermanently",
        "Net::HTTPFound",
        "Net::HTTPSeeOther",
        "Net::HTTPNotModified",
        "Net::HTTPTemporaryRedirect",
        "Net::HTTPPermanentRedirect",
        "Net::HTTPClientError",
        "Net::HTTPBadRequest",
        "Net::HTTPUnauthorized",
        "Net::HTTPForbidden",
        "Net::HTTPNotFound",
        "Net::HTTPMethodNotAllowed",
        "Net::HTTPNotAcceptable",
        "Net::HTTPRequestTimeout",
        "Net::HTTPConflict",
        "Net::HTTPGone",
        "Net::HTTPPreconditionFailed",
        "Net::HTTPPayloadTooLarge",
        "Net::HTTPUnprocessableEntity",
        "Net::HTTPUnprocessableContent",
        "Net::HTTPTooManyRequests",
        "Net::HTTPServerError",
        "Net::HTTPInternalServerError",
        "Net::HTTPNotImplemented",
        "Net::HTTPBadGateway",
        "Net::HTTPServiceUnavailable",
        "Net::HTTPGatewayTimeout",
    ] {
        register_stdlib_class(classes, response, &[], &[
            ("code", Ty::Str), ("body", str_or_nil.clone()), ("message", Ty::Str),
            ("http_version", Ty::Str),
            ("content_type", str_or_nil.clone()),
            ("[]", str_or_nil.clone()),
            ("key?", Ty::Bool),
        ]);
        classes.entry(ClassId(Symbol::from(response))).or_default().parent =
            Some(ClassId(Symbol::from("Net::HTTPResponse")));
    }
    // The implementation is bundled on Ruby/Spinel. Other targets
    // report the missing runtime at project emission.
    let string_io = Ty::Class { id: ClassId(Symbol::from("StringIO")), args: vec![].into() };
    register_stdlib_class(classes, "StringIO", &[], &[
        ("string", Ty::Str), ("<<", string_io),
    ]);
    // `OpenStruct.new(hash)` as an app wraps a configuration hash. Members
    // are read through `method_missing` (the OpenStruct arm in
    // `body/send.rs`), untyped; `to_h` without a block has Symbol keys.
    // Checked against CRuby and Spinel in tests/support/stdlib_rnp.rs.
    let open_struct = Ty::Class { id: ClassId(Symbol::from("OpenStruct")), args: vec![].into() };
    register_stdlib_class(classes, "OpenStruct", &[("new", open_struct)], &[
        ("to_h", Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) }),
    ]);
    // Open, not `method_missing` listed: a listed one would be dispatched to by name, and a member read is not a call to it.
    classes.entry(ClassId(Symbol::from("OpenStruct"))).or_default().open = true;
    // `StringScanner` (`require "strscan"`): the ruby family's own, spinel's
    // `packages/strscan`, whose native bindings these returns follow
    // (a pattern method answers nil on no match).
    let scanner = Ty::Class { id: ClassId(Symbol::from("StringScanner")), args: vec![].into() };
    let str_or_nil = || Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let int_or_nil = || Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };
    register_stdlib_class(classes, "StringScanner", &[], &[
        ("scan", str_or_nil()), ("check", str_or_nil()), ("scan_until", str_or_nil()),
        ("check_until", str_or_nil()), ("getch", str_or_nil()), ("get_byte", str_or_nil()),
        ("matched", str_or_nil()), ("[]", str_or_nil()), ("pre_match", str_or_nil()),
        ("post_match", str_or_nil()),
        ("match?", int_or_nil()), ("skip", int_or_nil()), ("exist?", int_or_nil()),
        ("skip_until", int_or_nil()), ("scan_byte", int_or_nil()), ("peek_byte", int_or_nil()),
        // Not `charpos`: spinel's binding answers the byte offset, not CRuby's character one.
        ("pos", Ty::Int), ("pos=", Ty::Int), ("rest_size", Ty::Int),
        ("eos?", Ty::Bool), ("matched?", Ty::Bool), ("rest?", Ty::Bool),
        ("peek", Ty::Str), ("rest", Ty::Str), ("string", Ty::Str),
        ("dup", scanner.clone()), ("clone", scanner.clone()), ("unscan", scanner.clone()),
        ("terminate", scanner.clone()), ("reset", scanner),
    ]);
    // `Vips::Image` (`require "vips"`): the ruby-vips gem on the ruby family,
    // the spinel-ruby-vips package on spinel, which answers these.
    let vips_image = Ty::Class { id: ClassId(Symbol::from("Vips::Image")), args: vec![].into() };
    register_stdlib_class(classes, "Vips", &[], &[]);
    classes.entry(ClassId(Symbol::from("Vips"))).or_default().is_module = true;
    register_stdlib_class(classes, "Vips::Image", &[
        ("new_from_file", vips_image.clone()), ("new_from_buffer", vips_image.clone()),
        ("thumbnail_buffer", vips_image.clone()), ("black", vips_image.clone()),
    ], &[
        ("width", Ty::Int), ("height", Ty::Int), ("bands", Ty::Int), ("has_alpha?", Ty::Bool),
        ("thumbnail_image", vips_image.clone()), ("add", vips_image.clone()), ("cast", vips_image),
        ("write_to_buffer", Ty::Str), ("write_to_file", Ty::Untyped),
    ]);
    // `Zlib` (`require "zlib"`): the ruby family's own, spinel's `packages/zlib`.
    let gzip_writer = Ty::Class { id: ClassId(Symbol::from("Zlib::GzipWriter")), args: vec![].into() };
    register_stdlib_class(classes, "Zlib", &[
        ("deflate", Ty::Str), ("inflate", Ty::Str), ("gzip", Ty::Str), ("gunzip", Ty::Str),
        ("crc32", Ty::Int), ("adler32", Ty::Int), ("zlib_version", Ty::Str),
    ], &[]);
    classes.entry(ClassId(Symbol::from("Zlib"))).or_default().is_module = true;
    register_stdlib_class(classes, "Zlib::GzipWriter", &[], &[
        ("write", Ty::Int), ("<<", gzip_writer.clone()), ("puts", Ty::Nil), ("print", Ty::Nil),
        // Not `finish`: spinel's package has `close` only.
        ("close", Ty::Untyped),
    ]);
    // The body typer admits only the explicit whole-message FINISH form.
    register_stdlib_class(classes, "Zlib::Deflate", &[("new", Ty::SelfInstance)], &[
        ("deflate", Ty::Str), ("close", Ty::Nil),
    ]);
    // `Zlib::Inflate.inflate(body)`: an HTTP client's deflate-encoded response.
    register_stdlib_class(classes, "Zlib::Inflate", &[("inflate", Ty::Str)], &[]);
    // A network client's names as it rescues, configures or checks a connection (excon, httpclient,
    // redis-client): the openssl, socket and io/wait libraries' on the ruby family, spinel's packages and
    // runtime there. Their methods are not modeled.
    // `result.is_a?(BigDecimal)` (liquid's number filters) and `OpenSSL::BN` (a signature's integers): the
    // bigdecimal and openssl libraries' classes on the ruby family, spinel's packages there.
    for name in ["OpenSSL::SSL::SSLSocket", "OpenSSL::SSL::SSLContext", "OpenSSL::ASN1::ASN1Data", "OpenSSL::BN", "BigDecimal"] {
        register_stdlib_class(classes, name, &[], &[]);
    }
    // `OneLogin::RubySaml` (`ruby-saml`): `runtime/spinel/ruby_saml.rb` on
    // Spinel, `require "onelogin/ruby-saml"` (the real gem) on the Ruby family.
    {
        let saml_settings = Ty::Class { id: ClassId(Symbol::from("OneLogin::RubySaml::Settings")), args: vec![].into() };
        let saml_str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };

        register_stdlib_class(classes, "OneLogin", &[], &[]);
        classes.entry(ClassId(Symbol::from("OneLogin"))).or_default().is_module = true;
        register_stdlib_class(classes, "OneLogin::RubySaml", &[], &[]);
        classes.entry(ClassId(Symbol::from("OneLogin::RubySaml"))).or_default().is_module = true;
        register_stdlib_class(classes, "OneLogin::RubySaml::ValidationError", &[], &[]);
        classes.entry(ClassId(Symbol::from("OneLogin::RubySaml::ValidationError"))).or_default().parent =
            Some(ClassId(Symbol::from("StandardError")));

        register_stdlib_class(classes, "OneLogin::RubySaml::Settings", &[
            ("new", Ty::SelfInstance),
        ], &[
            ("idp_sso_service_url", saml_str_or_nil.clone()),
            ("idp_sso_service_url=", Ty::Str),
            ("idp_cert", saml_str_or_nil.clone()),
            ("idp_cert=", Ty::Str),
            ("idp_cert_multi", Ty::Untyped),
            ("idp_cert_multi=", Ty::Untyped),
            ("idp_cert_fingerprint", saml_str_or_nil.clone()),
            ("idp_cert_fingerprint=", Ty::Str),
            ("idp_cert_fingerprint_algorithm", Ty::Untyped),
            ("idp_cert_fingerprint_algorithm=", Ty::Untyped),
            ("sp_entity_id", saml_str_or_nil.clone()),
            ("sp_entity_id=", Ty::Str),
            ("issuer", saml_str_or_nil.clone()),
            ("issuer=", Ty::Str),
            ("assertion_consumer_service_url", saml_str_or_nil.clone()),
            ("assertion_consumer_service_url=", Ty::Str),
            ("name_identifier_format", saml_str_or_nil.clone()),
            ("name_identifier_format=", Ty::Str),
            ("idp_entity_id", saml_str_or_nil.clone()),
            ("idp_entity_id=", Ty::Str),
            ("soft", Ty::Bool),
            ("soft=", Ty::Bool),
        ]);
        register_stdlib_class(classes, "OneLogin::RubySaml::Authrequest", &[
            ("new", Ty::SelfInstance),
        ], &[
            ("create", Ty::Str),
            ("uuid", Ty::Str),
            ("uuid=", Ty::Str),
            ("request_id", Ty::Str),
        ]);
        register_stdlib_class(classes, "OneLogin::RubySaml::Metadata", &[
            ("new", Ty::SelfInstance),
        ], &[
            ("generate", Ty::Str),
        ]);
        let saml_attrs = Ty::Class { id: ClassId(Symbol::from("OneLogin::RubySaml::Attributes")), args: vec![].into() };
        register_stdlib_class(classes, "OneLogin::RubySaml::Attributes", &[
            ("new", saml_attrs.clone()),
        ], &[
            ("single", saml_str_or_nil.clone()),
            ("[]", saml_str_or_nil.clone()),
            ("multi", Ty::Union { variants: vec![Ty::Array { elem: std::sync::Arc::new(saml_str_or_nil.clone()) }, Ty::Nil].into() }),
            ("include?", Ty::Bool),
            ("all", Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(saml_str_or_nil.clone()) }) }),
        ]);
        register_stdlib_class(classes, "OneLogin::RubySaml::Response", &[
            ("new", Ty::SelfInstance),
        ], &[
            ("is_valid?", Ty::Bool),
            ("errors", Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
            ("nameid", saml_str_or_nil.clone()),
            ("in_response_to", saml_str_or_nil),
            ("attributes", saml_attrs),
            ("settings", Ty::Union { variants: vec![saml_settings, Ty::Nil].into() }),
        ]);
    }
    for name in ["OpenSSL::ASN1", "IO::WaitReadable", "IO::WaitWritable"] {
        register_stdlib_class(classes, name, &[], &[]);
        classes.entry(ClassId(Symbol::from(name))).or_default().is_module = true;
    }
    register_stdlib_class(classes, "Zlib::GzipReader", &[("new", Ty::SelfInstance)], &[
        // Only argument-free reads are admitted by the body typer.
        ("read", Ty::Str),
    ]);
    // `Zip` (`rubyzip`): `runtime/spinel/rubyzip.rb` over Zlib on Spinel,
    // `require "zip"` (the real gem) on the Ruby family.
    {
        let yielding = |ret: Ty, yielded: Ty| -> Ty {
            Ty::Fn(Box::new(crate::ty::FnTy {
                params: Vec::new().into(),
                ret: std::sync::Arc::new(ret),
                block: Some(std::sync::Arc::new(yielded)),
                effects: Default::default(),
            }))
        };
        let zip_file = Ty::Class { id: ClassId(Symbol::from("Zip::File")), args: vec![].into() };
        let zip_entry = Ty::Class { id: ClassId(Symbol::from("Zip::Entry")), args: vec![].into() };
        let zip_in = Ty::Class { id: ClassId(Symbol::from("Zip::EntryInputStream")), args: vec![].into() };
        let zip_input = Ty::Class { id: ClassId(Symbol::from("Zip::InputStream")), args: vec![].into() };
        let zip_buf = Ty::Class { id: ClassId(Symbol::from("Zip::BufferIO")), args: vec![].into() };
        let zip_out = Ty::Class { id: ClassId(Symbol::from("Zip::OutputStream")), args: vec![].into() };
        let str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };

        let time = Ty::Class { id: ClassId(Symbol::from("Time")), args: vec![].into() };
        let strs = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
        let entries = Ty::Array { elem: std::sync::Arc::new(zip_entry.clone()) };
        let int_or_nil = Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };

        let mut settings = vec![("default_compression", Ty::Int), ("default_compression=", Ty::Int)];
        for (reader, writer) in [
            ("on_exists_proc", "on_exists_proc="),
            ("continue_on_exists_proc", "continue_on_exists_proc="),
            ("sort_entries", "sort_entries="),
            ("unicode_names", "unicode_names="),
            ("write_zip64_support", "write_zip64_support="),
            ("warn_invalid_date", "warn_invalid_date="),
            ("case_insensitive_match", "case_insensitive_match="),
            ("validate_entry_sizes", "validate_entry_sizes="),
        ] {
            settings.extend([(reader, Ty::Bool), (writer, Ty::Bool)]);
        }
        register_stdlib_class(classes, "Zip", &settings, &[]);
        classes.entry(ClassId(Symbol::from("Zip"))).or_default().is_module = true;

        for exc in ZIP_ERRORS {
            register_stdlib_class(classes, exc, &[], &exception_surface);
            if *exc != "Zip::Error" {
                classes.entry(ClassId(Symbol::from(*exc))).or_default().parent =
                    Some(ClassId(Symbol::from("Zip::Error")));
            }
        }

        register_stdlib_class(classes, "Zip::BufferIO", &[
            ("new", zip_buf.clone()),
        ], &[
            ("write", Ty::Int),
            ("<<", zip_buf.clone()),
            ("print", Ty::Nil),
            ("puts", Ty::Nil),
            ("printf", Ty::Nil),
            ("binmode", zip_buf.clone()),
            ("flush", zip_buf.clone()),
            ("string", Ty::Str),
            ("bytesize", Ty::Int),
            ("size", Ty::Int),
            ("pos", Ty::Int),
            ("pos=", Ty::Int),
            ("rewind", Ty::Int),
            ("eof?", Ty::Bool),
            ("read", str_or_nil.clone()),
            ("close", Ty::Nil),
            ("closed?", Ty::Bool),
        ]);

        register_stdlib_class(classes, "Zip::EntryInputStream", &[], &[
            ("read", str_or_nil.clone()),
            ("sysread", str_or_nil.clone()),
            ("gets", str_or_nil.clone()),
            ("readline", Ty::Str),
            ("readlines", strs.clone()),
            ("each_line", yielding(Ty::Untyped, Ty::Str)),
            ("lineno", Ty::Int),
            ("pos", Ty::Int),
            ("size", Ty::Int),
            ("rewind", Ty::Int),
            ("eof", Ty::Bool),
            ("eof?", Ty::Bool),
            ("close", Ty::Nil),
            ("closed?", Ty::Bool),
        ]);

        register_stdlib_class(classes, "Zip::InputStream", &[
            ("new", zip_input.clone()),
            ("open", yielding(Ty::Untyped, zip_input.clone())),
            ("open_buffer", yielding(Ty::Untyped, zip_input.clone())),
        ], &[
            ("get_next_entry", Ty::Union { variants: vec![zip_entry.clone(), Ty::Nil].into() }),
            ("read", str_or_nil.clone()),
            ("sysread", str_or_nil.clone()),
            ("gets", str_or_nil.clone()),
            ("readlines", strs),
            ("each_line", yielding(Ty::Untyped, Ty::Str)),
            ("eof?", Ty::Bool),
            ("rewind", Ty::Int),
            ("close", Ty::Nil),
            ("closed?", Ty::Bool),
        ]);

        register_stdlib_class(classes, "Zip::Entry", &[("new", zip_entry.clone())], &[
            ("name", Ty::Str),
            ("name=", Ty::Str),
            ("to_s", Ty::Str),
            ("comment", Ty::Str),
            ("comment=", Ty::Str),
            ("size", Ty::Int),
            ("compressed_size", Ty::Int),
            ("crc", Ty::Int),
            ("compression_method", Ty::Int),
            ("compression_method=", Ty::Int),
            ("compression_level", Ty::Int),
            ("time", time.clone()),
            ("time=", time.clone()),
            ("mtime", time.clone()),
            ("mtime=", time),
            ("unix_perms", int_or_nil),
            ("unix_perms=", Ty::Untyped),
            ("ftype", Ty::Sym),
            ("directory?", Ty::Bool),
            ("file?", Ty::Bool),
            ("symlink?", Ty::Bool),
            ("encrypted?", Ty::Bool),
            ("name_is_directory?", Ty::Bool),
            ("name_safe?", Ty::Bool),
            ("parent_as_string", str_or_nil),
            ("get_input_stream", yielding(Ty::Untyped, zip_in.clone())),
            ("extract", yielding(zip_entry.clone(), zip_entry.clone())),
            ("set_extra_attributes_on_path", Ty::Untyped),
        ]);

        register_stdlib_class(classes, "Zip::File", &[
            ("new", zip_file.clone()),
            ("open", yielding(Ty::Untyped, zip_file.clone())),
            ("open_buffer", yielding(Ty::Untyped, zip_file.clone())),
            ("foreach", yielding(Ty::Untyped, zip_entry.clone())),
            ("count_entries", Ty::Int),
            ("extract_all", Ty::Untyped),
            ("add_recursive", Ty::Untyped),
        ], &[
            ("name", Ty::Str),
            ("to_s", Ty::Str),
            ("comment", Ty::Str),
            ("comment=", Ty::Str),
            ("size", Ty::Int),
            ("entries", entries.clone()),
            ("each", yielding(entries.clone(), zip_entry.clone())),
            ("glob", yielding(entries, zip_entry.clone())),
            ("find_entry", Ty::Union { variants: vec![zip_entry.clone(), Ty::Nil].into() }),
            ("get_entry", zip_entry.clone()),
            ("get_input_stream", yielding(Ty::Untyped, zip_in)),
            ("get_output_stream", yielding(Ty::Untyped, zip_buf.clone())),
            ("read", Ty::Str),
            ("add", Ty::Untyped),
            ("add_stored", Ty::Untyped),
            ("add_recursive", zip_file.clone()),
            ("mkdir", Ty::Untyped),
            ("remove", Ty::Untyped),
            ("rename", Ty::Untyped),
            ("replace", Ty::Untyped),
            ("extract", yielding(Ty::Untyped, zip_entry.clone())),
            ("extract_all", yielding(zip_file, zip_entry.clone())),
            ("commit", Ty::Untyped),
            ("commit_required?", Ty::Bool),
            ("write_buffer", zip_buf.clone()),
            ("restore_ownership=", Ty::Bool),
            ("restore_permissions=", Ty::Bool),
            ("restore_times=", Ty::Bool),
            ("close", Ty::Untyped),
        ]);
        let file = classes.entry(ClassId(Symbol::from("Zip::File"))).or_default();
        file.includes.push(ClassId(Symbol::from("Enumerable")));
        file.each_forwards_block = true;

        register_stdlib_class(classes, "Zip::OutputStream", &[
            ("new", zip_out.clone()),
            ("open", yielding(Ty::Untyped, zip_out.clone())),
            ("write_buffer", yielding(zip_buf.clone(), zip_out.clone())),
        ], &[
            ("put_next_entry", zip_entry),
            ("write", Ty::Int),
            ("<<", zip_out),
            ("print", Ty::Nil),
            ("puts", Ty::Untyped),
            ("printf", Ty::Nil),
            ("putc", Ty::Untyped),
            ("comment", Ty::Str),
            ("comment=", Ty::Str),
            ("close", Ty::Untyped),
            ("close_buffer", zip_buf),
        ]);
    }
    // `IO` / `Process` / `Timeout` — Campfire tip names these as Consts
    // in indexed app source (`time_limited_video_previewer`, web-push
    // connection pool, unfurl deadline). They were listed in
    // `RUBY_TOP_LEVEL` (declared-type noise) but never registered, so
    // Const resolution raised Unsupported. Register the class objects
    // for Const resolution only. Class-method returns for `Process.*`,
    // `Timeout.timeout`, and `IO.popen` / `copy_stream` live in the
    // send special-cases (`body/send.rs`) — catalog entries would win
    // before those cases and kill unit-aware `clock_gettime` (Float for
    // `:millisecond`). Nested *namespace* Consts (`Process::CLOCK_*`)
    // stay empty ClassIds. Value Consts
    // (`IO::NULL` / `File::NULL`) are typed Strings via CORE_RBS — do
    // not also register them here or the ClassId fallback disagrees.
    // Instance methods on an `IO` handle still belong here. `winsize` /
    // `winsize=` wait on carrying `require "io/console"` into the
    // emitted tree; admitting them without that load is check-quiet /
    // runtime `NoMethodError`.
    let io = Ty::Class { id: ClassId(Symbol::from("IO")), args: vec![].into() };
    register_stdlib_class(classes, "IO", &[], &[
        ("pid", Ty::Int),
        ("read", Ty::Str),
        ("readpartial", Ty::Str),
        ("write", Ty::Int),
        ("closed?", Ty::Bool),
        ("rewind", Ty::Int),
        ("binmode", io.clone()),
        ("close", Ty::Nil),
        // Writing to a stream: `STDERR.puts "…"`.
        ("puts", Ty::Nil),
        ("print", Ty::Nil),
        ("flush", io.clone()),
        ("sync", Ty::Bool),
        ("tty?", Ty::Bool),
        ("fileno", Ty::Int),
    ]);
    // `File < IO` — Ruby's hierarchy (not a PTY detail). File's class
    // methods are registered earlier; the parent is set once `IO` exists
    // so instance methods (`readpartial`, `closed?`, …) resolve on a
    // File handle, including `PTY.spawn`'s reader/writer.
    classes
        .get_mut(&ClassId(Symbol::from("File")))
        .expect("File registered above")
        .parent = Some(ClassId(Symbol::from("IO")));
    // Not under File: a Tempfile delegates to one, and `is_a?(File)` is false.
    register_stdlib_class(classes, "Tempfile", &[
        ("new", class("Tempfile")), ("create", Ty::Untyped), ("open", Ty::Untyped),
    ], &[
        ("path", Ty::Str), ("to_path", Ty::Str),
        ("size", Ty::Int), ("length", Ty::Int),
        ("read", Ty::Str), ("write", Ty::Int),
        ("puts", Ty::Nil), ("print", Ty::Nil), ("<<", Ty::Untyped),
        ("rewind", Ty::Int), ("flush", Ty::Untyped), ("binmode", Ty::Untyped),
        ("close", Ty::Nil), ("close!", Ty::Nil), ("closed?", Ty::Bool),
        ("unlink", Ty::Untyped), ("delete", Ty::Untyped),
        ("open", Ty::Untyped), ("fileno", Ty::Int),
    ]);
    // `require "pty"`. `PTY.spawn`'s return is a send special case: its
    // block form answers nil; block yields are typed in `block_params_for`.
    register_stdlib_class(classes, "PTY", &[], &[]);
    // A default gem a booted Rails app has already loaded; the BUNDLED
    // row emits its require.
    register_stdlib_class(classes, "Shellwords", &[
        ("escape", Ty::Str), ("shellescape", Ty::Str),
        ("join", Ty::Str), ("shelljoin", Ty::Str),
        ("split", str_arr()), ("shellsplit", str_arr()), ("shellwords", str_arr()),
    ], &[]);
    // Ruby's core modules a gem's process code reaches (a shutdown trap, a
    // cache's Marshal round trip, a file probe); spinel's runtime answers them too.
    register_stdlib_class(classes, "Signal", &[
        ("trap", Ty::Untyped),
        ("list", Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Int) }),
    ], &[]);
    register_stdlib_class(classes, "FileTest", &[
        ("exist?", Ty::Bool), ("file?", Ty::Bool), ("directory?", Ty::Bool),
        ("zero?", Ty::Bool), ("empty?", Ty::Bool),
    ], &[]);
    // (`dump` untyped: given an IO it writes there and answers the IO, not the bytes)
    register_stdlib_class(classes, "Marshal", &[("dump", Ty::Untyped), ("load", Ty::Untyped), ("restore", Ty::Untyped)], &[]);
    for module in ["Signal", "FileTest", "Marshal"] {
        classes.entry(ClassId(Symbol::from(module))).or_default().is_module = true;
    }
    register_stdlib_class(classes, "Fiber", &[
        ("new", class("Fiber")), ("yield", Ty::Untyped), ("current", class("Fiber")),
    ], &[("resume", Ty::Untyped), ("alive?", Ty::Bool)]);
    // CRuby's default gem; Spinel ships the same SpellChecker in its
    // did_you_mean package. The dictionary can contain Strings or Symbols.
    register_stdlib_class(classes, "DidYouMean::SpellChecker", &[
        ("new", class("DidYouMean::SpellChecker")),
    ], &[("correct", untyped_arr())]);
    register_stdlib_class(classes, "Process", &[], &[]);
    register_stdlib_class(classes, "Process::Status", &[], &[
        ("success?", Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() }),
        ("exited?", Ty::Bool),
        ("exitstatus", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("signaled?", Ty::Bool),
        ("termsig", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("stopped?", Ty::Bool),
        ("stopsig", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
        ("pid", Ty::Int),
        ("to_i", Ty::Int),
        ("to_s", Ty::Str),
        ("inspect", Ty::Str),
        ("==", Ty::Bool),
    ]);
    register_stdlib_class(classes, "Process::CLOCK_MONOTONIC", &[], &[]);
    register_stdlib_class(classes, "Process::CLOCK_REALTIME", &[], &[]);
    register_stdlib_class(classes, "Process::CLOCK_PROCESS_CPUTIME_ID", &[], &[]);
    register_stdlib_class(classes, "Process::CLOCK_THREAD_CPUTIME_ID", &[], &[]);
    // Module Const only — `timeout` return is the send special-case.
    // Exception is `Timeout::Error` above. CRuby loads via BUNDLED
    // `require "timeout"`; Spinel gets `runtime/ruby/timeout.rb`.
    register_stdlib_class(classes, "Timeout", &[], &[]);
    // GC / OpenSSL::HMAC / Enumerator::Product / Enumerator::Lazy (and
    // FileUtils' `mkdir_p` / `cp`, in its registration above), as an API
    // reaches for them: `GC.start` between batches, an HMAC
    // signature of a webhook payload, `Enumerator::Product.new(*lists)` over
    // route segments, and `is_a?(Enumerator::Lazy)` in a serializer. Only
    // the calls checked against CRuby and Spinel are registered
    // (tests/support/stdlib_rnp.rs); another FileUtils call stays a dispatch
    // error rather than a guess. Each library is loaded by its emitted
    // require; on Spinel by its fileutils / openssl package.
    register_stdlib_class(classes, "GC", &[("start", Ty::Nil)], &[]);
    register_stdlib_class(classes, "OpenSSL::HMAC", &[("digest", Ty::Str), ("hexdigest", Ty::Str)], &[]);
    register_stdlib_class(classes, "OpenSSL", &[("fixed_length_secure_compare", Ty::Bool), ("secure_compare", Ty::Bool)], &[]);
    register_stdlib_class(classes, "OpenSSL::KDF", &[("hkdf", Ty::Str)], &[]);
    // Spinel's GCM surface; constructors and mode switches preserve the receiving subclass.
    register_stdlib_class(classes, "OpenSSL::Cipher", &[("new", Ty::SelfInstance)], &[
        ("encrypt", Ty::SelfInstance), ("decrypt", Ty::SelfInstance),
        ("update", Ty::Str), ("final", Ty::Str), ("auth_tag", Ty::Str),
        ("random_key", Ty::Str), ("random_iv", Ty::Str),
        ("key=", Ty::Str), ("iv=", Ty::Str), ("auth_tag=", Ty::Str), ("auth_data=", Ty::Str),
    ]);
    register_stdlib_class(classes, "OpenSSL::PKey", &[("read", Ty::Untyped), ("new_raw_private_key", class("OpenSSL::PKey::PKey"))], &[]);
    register_stdlib_class(classes, "OpenSSL::PKey::PKey", &[], &[("sign", Ty::Str), ("verify", Ty::Bool)]);
    register_stdlib_class(
        classes,
        "OpenSSL::PKey::RSA",
        &[("new", Ty::SelfInstance), ("generate", Ty::SelfInstance), ("create", Ty::SelfInstance)],
        &[
            ("sign", Ty::Str), ("verify", Ty::Bool), ("public_key", class("OpenSSL::PKey::RSA")),
            ("private?", Ty::Bool), ("public?", Ty::Bool), ("to_der", Ty::Str), ("to_pem", Ty::Str),
        ],
    );
    classes.get_mut(&ClassId(Symbol::from("OpenSSL::PKey::RSA"))).unwrap().parent =
        Some(ClassId(Symbol::from("OpenSSL::PKey::PKey")));
    register_stdlib_class(classes, "OpenSSL::X509::Certificate", &[("new", Ty::SelfInstance)], &[
        ("public_key", class("OpenSSL::PKey::PKey")), ("to_der", Ty::Str), ("to_pem", Ty::Str),
    ]);
    register_stdlib_class(classes, "OpenSSL::PKey::EC", &[("generate", Ty::Untyped)], &[
        ("private?", Ty::Bool), ("group", class("OpenSSL::PKey::EC::Group")),
        ("public_to_der", Ty::Str), ("private_to_der", Ty::Str), ("private_to_pem", Ty::Str),
        ("dsa_sign_asn1", Ty::Str), ("dsa_verify_asn1", Ty::Bool),
    ]);
    register_stdlib_class(classes, "OpenSSL::PKey::EC::Group", &[], &[("curve_name", Ty::Str)]);
    // The names spinel's openssl package has, as jwt builds a key or a signature from them; their methods are not modeled.
    for name in [
        "OpenSSL::ASN1::Sequence", "OpenSSL::ASN1::Integer", "OpenSSL::ASN1::ObjectId", "OpenSSL::ASN1::BitString",
        "OpenSSL::ASN1::OctetString", "OpenSSL::ASN1::UTF8String", "OpenSSL::PKey::EC::Point", "OpenSSL::X509::Store",
    ] {
        register_stdlib_class(classes, name, &[], &[]);
    }
    // `OpenSSL::HMAC.digest(OpenSSL::Digest.new("sha1"), key, data)`: rotp's one-time codes.
    for name in ["OpenSSL::Digest", "OpenSSL::Digest::SHA1", "OpenSSL::Digest::SHA256", "OpenSSL::Digest::SHA384", "OpenSSL::Digest::SHA512", "OpenSSL::Digest::MD5"] {
        let digest = Ty::Class { id: ClassId(Symbol::from(name)), args: vec![].into() };
        register_stdlib_class(classes, name, &[("new", if matches!(name, "OpenSSL::Digest::SHA384" | "OpenSSL::Digest::SHA512") { Ty::Untyped } else { digest })], &[
            ("name", Ty::Str), ("digest", Ty::Str), ("hexdigest", Ty::Str),
        ]);
        if name != "OpenSSL::Digest" {
            register_stdlib_class(classes, name, &[("digest", Ty::Str), ("hexdigest", Ty::Str)], &[]);
            classes.get_mut(&ClassId(Symbol::from(name))).unwrap().parent = Some(ClassId(Symbol::from("OpenSSL::Digest")));
        }
    }
    let product = Ty::Class { id: ClassId(Symbol::from("Enumerator::Product")), args: vec![].into() };
    let lazy = Ty::Class { id: ClassId(Symbol::from("Enumerator::Lazy")), args: vec![].into() };
    register_stdlib_class(classes, "Enumerator::Product", &[("new", product)], &[
        // `size` is left out: it answers nil or Float::INFINITY for an
        // unsized or endless factor, and it is not checked on both lanes.
        ("to_a", Ty::Array { elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }) }),
        ("lazy", lazy.clone()),
    ]);
    // `Enumerator::Chain.new(*enumerators)` followed by `select`, `each` or
    // `lazy`, as an API walks several generated path lists as one; and the
    // lazy chain's filters. Element types are untyped (neither class is
    // parameterized here). Only calls checked against CRuby and Spinel.
    let chain = Ty::Class { id: ClassId(Symbol::from("Enumerator::Chain")), args: vec![].into() };
    let elems = Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
    register_stdlib_class(classes, "Enumerator::Chain", &[("new", chain)], &[
        ("each", Ty::Untyped),
        ("select", elems.clone()), ("filter", elems.clone()), ("reject", elems.clone()),
        ("map", elems.clone()), ("to_a", elems.clone()),
        ("lazy", lazy.clone()),
    ]);
    register_stdlib_class(classes, "Enumerator::Lazy", &[], &[
        ("select", lazy.clone()), ("filter", lazy.clone()), ("reject", lazy.clone()),
        ("map", lazy.clone()), ("filter_map", lazy.clone()),
        ("first", Ty::Untyped), ("to_a", elems.clone()), ("force", elems),
    ]);
    // JSON dispatch is already intrinsic in BodyTyper and the emitters;
    // a source-backed reference must also recognize its exact namespace.
    register_stdlib_class(classes, "JSON", &[], &[]);
    // Ruby and Spinel provide both core classes. The existing constructor
    // rule carries Struct.new's value into an assigned constant, so reads
    // of that constant and Mutex.new retain their source expressions.
    // Do not invent member or synchronization return types here.
    register_stdlib_class(classes, "Struct", &[], &[]);
    // `Range.new(0, n)` (flag_shih_tzu); its answer is typed off the bounds in dispatch.
    register_stdlib_class(classes, "Range", &[], &[]);
    // `default.is_a?(Proc) ? default.call : default` (rails-settings-cached):
    // what a value that only proved itself a Proc answers is not known.
    register_stdlib_class(classes, "Proc", &[], &[
        ("call", Ty::Untyped), ("arity", Ty::Int), ("lambda?", Ty::Bool),
    ]);
    // `Method.method_defined?(:source_location)` (aasm's invokers): the class as a value only.
    register_stdlib_class(classes, "Method", &[], &[]);
    // Rubygems' version value, which the ruby family and spinel load with Ruby itself.
    {
        let version = || Ty::Class { id: ClassId(Symbol::from("Gem::Version")), args: vec![].into() };
        register_stdlib_class(classes, "Gem::Version", &[("correct?", Ty::Bool)], &[
            ("<=>", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
            ("<", Ty::Bool), ("<=", Ty::Bool), (">", Ty::Bool), (">=", Ty::Bool), ("==", Ty::Bool),
            ("eql?", Ty::Bool), ("hash", Ty::Int),
            ("to_s", Ty::Str), ("version", Ty::Str), ("prerelease?", Ty::Bool),
            ("release", version()), ("bump", version()),
        ]);
    }
    {
        let gem = classes.entry(ClassId(Symbol::from("Gem"))).or_default();
        gem.is_module = true;
        gem.class_methods.entry(Symbol::from("win_platform?")).or_insert(Ty::Bool);
        gem.class_methods.entry(Symbol::from("java_platform?")).or_insert(Ty::Bool);
        // Not a spec type: the specs are RubyGems' objects, and a compiled program activates none.
        gem.class_methods
            .entry(Symbol::from("loaded_specs"))
            .or_insert(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) });
    }
    // `require "rubygems/package"`: RubyGems' built-in tar writer/reader (`Gem::Package::TarWriter`,
    // `Gem::Package::TarReader`) shipped with Ruby's default rubygems library.
    {
        let pkg = classes.entry(ClassId(Symbol::from("Gem::Package"))).or_default();
        pkg.is_module = true;
        register_stdlib_class(classes, "Gem::Package::TarWriter", &[("new", Ty::SelfInstance)], &[
            ("add_file", Ty::SelfInstance),
            ("add_file_simple", Ty::SelfInstance),
            ("mkdir", Ty::SelfInstance),
            ("close", Ty::Nil),
            ("closed?", Ty::Bool),
            ("flush", Ty::Nil),
        ]);
        register_stdlib_class(classes, "Gem::Package::TarReader::Entry", &[], &[
            ("full_name", Ty::Str),
            ("read", Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
            ("file?", Ty::Bool),
            ("directory?", Ty::Bool),
            ("symlink?", Ty::Bool),
            ("size", Ty::Int),
            ("header", Ty::Untyped),
            ("close", Ty::Nil),
            ("closed?", Ty::Bool),
        ]);
        register_stdlib_class(classes, "Gem::Package::TarReader", &[("new", Ty::SelfInstance)], &[
            ("each", Ty::SelfInstance),
            ("each_entry", Ty::SelfInstance),
            ("rewind", Ty::Nil),
            ("close", Ty::Nil),
            ("closed?", Ty::Bool),
        ]);
    }
    // Ruby's exact fraction (tzinfo's Timestamp keeps its sub-second as one); CRuby and spinel both carry it.
    {
        let rational = || Ty::Class { id: ClassId(Symbol::from("Rational")), args: vec![].into() };
        register_stdlib_class(classes, "Rational", &[], &[
            ("numerator", Ty::Int), ("denominator", Ty::Int),
            ("to_i", Ty::Int), ("to_f", Ty::Float), ("to_r", rational()), ("rationalize", rational()), ("to_s", Ty::Str), ("inspect", Ty::Str),
            ("+", rational()), ("-", rational()), ("*", rational()), ("/", rational()), ("**", rational()), ("%", rational()),
            ("-@", rational()), ("+@", rational()), ("abs", rational()),
            ("<", Ty::Bool), ("<=", Ty::Bool), (">", Ty::Bool), (">=", Ty::Bool), ("==", Ty::Bool),
            ("<=>", Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }),
            ("zero?", Ty::Bool), ("negative?", Ty::Bool), ("positive?", Ty::Bool),
            // The digit-count forms answer a Rational; `body/send.rs` reads the count.
            ("floor", Ty::Int), ("ceil", Ty::Int), ("round", Ty::Int), ("truncate", Ty::Int),
            ("fdiv", Ty::Float), ("hash", Ty::Int), ("eql?", Ty::Bool),
        ]);
    }
    register_stdlib_class(classes, "Mutex", &[], &[]);
    // `require "weakref"`: Ruby's own on the ruby family, packages/weakref
    // on spinel. `__getobj__` answers whatever the reference was made over,
    // so it stays untyped. `weakref_alive?` is true, nil once the object is
    // collected, and the String "instance-variable" for a reference to
    // true, false or nil. The referent's other methods are not modeled on
    // the reference: CRuby forwards them through method_missing, spinel's
    // package does not, so an app that runs on both reads the object with
    // `__getobj__` and calls that. Spinel hands out no weak references:
    // its package keeps the referent alive as long as the WeakRef, and
    // `weakref_alive?` is always true there, so a WeakRef-keyed cache that
    // frees memory on the ruby family never frees it on spinel.
    let weak_ref = class("WeakRef");
    register_stdlib_class(classes, "WeakRef", &[("new", weak_ref)], &[
        ("weakref_alive?", Ty::Union { variants: vec![Ty::Bool, Ty::Str, Ty::Nil].into() }),
        ("__getobj__", Ty::Untyped), ("__setobj__", Ty::Untyped),
    ]);
    // `require "observer"`: the mixin an `include Observable` names. Its
    // methods answer what observer.rb's do: `changed` and `changed?` the
    // state flag, `count_observers` the count; the rest hand back the
    // observer list or an observer, which no caller reads.
    register_stdlib_class(classes, "Observable", &[], &[
        ("add_observer", Ty::Untyped), ("delete_observer", Ty::Untyped), ("delete_observers", Ty::Untyped),
        ("count_observers", Ty::Int), ("changed", Ty::Bool), ("changed?", Ty::Bool),
        ("notify_observers", Ty::Untyped),
    ]);
    // The queue constructors, Thread's core aliases, and the standard
    // mixins likewise need exact entries for source constant resolution.
    // No queue element, synchronization or mixin method types are added;
    // the Ruby-family runtimes supply the actual behavior.
    for name in ["Queue", "SizedQueue", "Thread::Queue", "Thread::SizedQueue",
        "Thread::Mutex", "Comparable", "Enumerable"] {
        register_stdlib_class(classes, name, &[], &[]);
    }
    // Ruby and Spinel supply these too, once the BUNDLED requires are
    // written. Only the calls checked on both (tests/stdlib_constant_execution.rs)
    // are typed; what `ConditionVariable#wait` answers is not checked, so it
    // stays untyped. `Find.find` answers nil with a block and an Enumerator
    // without one, so it stays untyped as `File.open` does.
    register_stdlib_class(classes, "Monitor", &[], &[]);
    // `include MonitorMixin` (message_bus's `Synchronizer`): its `synchronize` is Monitor's, answering the block.
    register_stdlib_class(classes, "MonitorMixin", &[], &[]);
    for name in ["ConditionVariable", "Thread::ConditionVariable"] {
        let condition_variable = Ty::Class { id: ClassId(Symbol::from(name)), args: vec![].into() };
        register_stdlib_class(classes, name, &[], &[
            ("signal", condition_variable.clone()),
            ("broadcast", condition_variable),
            ("wait", Ty::Untyped),
        ]);
    }
    let unix_socket = Ty::Class { id: ClassId(Symbol::from("UNIXSocket")), args: vec![].into() };
    register_stdlib_class(classes, "UNIXSocket", &[], &[]);
    register_stdlib_class(classes, "UNIXServer", &[], &[("accept", unix_socket)]);
    classes.get_mut(&ClassId(Symbol::from("UNIXSocket"))).expect("registered above").parent =
        Some(ClassId(Symbol::from("IO")));
    classes.get_mut(&ClassId(Symbol::from("UNIXServer"))).expect("registered above").parent =
        Some(ClassId(Symbol::from("UNIXSocket")));
    register_stdlib_class(classes, "Open3", &[
        ("capture3", Ty::Tuple { elems: vec![Ty::Str, Ty::Str, Ty::Untyped].into() }),
    ], &[]);
    register_stdlib_class(classes, "Find", &[("find", Ty::Untyped), ("prune", Ty::Bottom)], &[]);
    register_stdlib_class(classes, "Prism", &[
        ("parse", Ty::Untyped),
        ("parse_file", Ty::Untyped),
        ("lex", Ty::Untyped),
        ("lex_file", Ty::Untyped),
    ], &[]);
    for name in ["Prism::ParseResult", "Prism::Node"] {
        register_stdlib_class(classes, name, &[], &[]);
    }
    for (class, method) in BUILTIN_BLOCK_VALUE_METHODS {
        classes
            .entry(ClassId(Symbol::from(*class)))
            .or_default()
            .block_value_methods
            .insert(Symbol::from(*method));
    }
    // `Array.wrap` is folded by `lower::enumerable_ext` before emit.
    // Registered so the analyzer does not report it as unknown. The
    // element type is not known from a scalar argument.
    register_stdlib_class(
        classes,
        "Array",
        &[("wrap", Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) })],
        &[],
    );
    // CRuby supplies Sets here, the Spinel port supplies Arrays. Both
    // implement the collection operations the app uses; don't invent
    // one concrete representation for the two runtimes.
    register_stdlib_class(classes, "Rails::HTML5::SafeListSanitizer", &[
        ("allowed_tags", Ty::Union { variants: vec![Ty::Array { elem: std::sync::Arc::new(Ty::Str) }, Ty::Class { id: ClassId(Symbol::from("Set")), args: vec![].into() }].into() }),
        ("allowed_attributes", Ty::Union { variants: vec![Ty::Array { elem: std::sync::Arc::new(Ty::Str) }, Ty::Class { id: ClassId(Symbol::from("Set")), args: vec![].into() }].into() }),
    ], &[]);
    // `Set` is a value type: `Set.new` yields `Class { Set }` (via the
    // universal `.new`), then these instance methods dispatch on it.
    // Mutators return the receiver (self) for chaining; element-typed
    // accessors are `Untyped` (Set isn't parameterized here).
    let set_self = Ty::Class { id: ClassId(Symbol::from("Set")), args: vec![].into() };
    // Enumerable's filters and sorts answer an Array, not a Set.
    let untyped_array = Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
    register_stdlib_class(classes, "Set", &[("[]", set_self.clone())], &[
        ("<<", set_self.clone()), ("add", set_self.clone()),
        ("delete", set_self.clone()), ("merge", set_self.clone()),
        ("subtract", set_self.clone()), ("clear", set_self.clone()),
        ("keep_if", set_self.clone()), ("delete_if", set_self.clone()),
        ("|", set_self.clone()), ("&", set_self.clone()),
        ("-", set_self.clone()), ("+", set_self.clone()), ("^", set_self.clone()),
        ("union", set_self.clone()), ("intersection", set_self.clone()),
        ("difference", set_self.clone()),
        ("dup", set_self.clone()), ("to_set", set_self.clone()),
        ("add?", Ty::Untyped),
        ("delete?", Ty::Union { variants: vec![set_self.clone(), Ty::Nil].into() }),
        ("each", Ty::Untyped),
        ("map", untyped_array.clone()), ("flat_map", untyped_array.clone()),
        ("filter_map", untyped_array.clone()),
        ("select", untyped_array.clone()), ("filter", untyped_array.clone()),
        ("reject", untyped_array.clone()),
        ("sort", untyped_array.clone()), ("sort_by", untyped_array.clone()),
        ("partition", Ty::Array { elem: std::sync::Arc::new(untyped_array.clone()) }),
        ("to_a", untyped_array.clone()),
        ("find", Ty::Untyped), ("detect", Ty::Untyped),
        ("first", Ty::Untyped),
        ("max", Ty::Untyped), ("min", Ty::Untyped),
        ("max_by", Ty::Untyped), ("min_by", Ty::Untyped),
        ("sum", Ty::Untyped), ("inject", Ty::Untyped), ("reduce", Ty::Untyped),
        ("each_with_object", Ty::Untyped),
        ("group_by", Ty::Hash {
            key: std::sync::Arc::new(Ty::Untyped),
            value: std::sync::Arc::new(untyped_array.clone()),
        }),
        ("include?", Ty::Bool), ("member?", Ty::Bool), ("empty?", Ty::Bool),
        ("any?", Ty::Bool), ("all?", Ty::Bool), ("none?", Ty::Bool), ("one?", Ty::Bool),
        ("intersect?", Ty::Bool), ("disjoint?", Ty::Bool),
        ("exclude?", Ty::Bool),
        ("size", Ty::Int), ("length", Ty::Int), ("count", Ty::Int),
        ("subset?", Ty::Bool), ("superset?", Ty::Bool),
    ]);

    // Gem / ecosystem catalog (`crate::catalog::gems`). Targeting
    // Rails realistically means targeting its gem ecosystem;
    // rather than enumerate every gem, we register the surface
    // apps actually call (Arel, ROTP, Nokogiri, …) by discovery.
    // Registered like the stdlib singletons — `or_insert`, so a
    // user class of the same name still wins.
    for gem in crate::catalog::GEM_CATALOG {
        // Not over a class compiled from its source: `or_insert` yields only to the class's own methods, not its modules'.
        if gem_classes.contains(&ClassId(Symbol::from(gem.name))) {
            continue;
        }
        let class_methods: Vec<(&str, Ty)> =
            gem.class_methods.iter().map(|(n, k)| (*n, k.to_ty())).collect();
        let instance_methods: Vec<(&str, Ty)> =
            gem.instance_methods.iter().map(|(n, k)| (*n, k.to_ty())).collect();
        register_stdlib_class(classes, gem.name, &class_methods, &instance_methods);
    }
}

/// Library methods that answer their block's value, by Ruby's (or
/// ActiveSupport's) definition rather than by inference:
/// `mutex.synchronize { … }` — campfire's `ResponseCache#version` is
/// `@mutex.synchronize { current_version }` — and a cache `fetch`, which
/// answers the block's value on a miss and what such a block wrote on a
/// hit. Only an informative block type is adopted (`block_value_return`).
/// Re-seeded after every harvest of the app's own block-value methods
/// (`Analyzer::harvest_block_value_methods`), which starts from empty.
pub(crate) const BUILTIN_BLOCK_VALUE_METHODS: &[(&str, &str)] = &[
    ("Mutex", "synchronize"),
    ("Thread::Mutex", "synchronize"),
    ("Monitor", "synchronize"),
    ("MonitorMixin", "synchronize"),
    ("ActiveSupport::Cache::MemoryStore", "fetch"),
    ("ActiveSupport::Cache::NullStore", "fetch"),
    ("ActiveSupport::Cache::Store", "fetch"),
    ("ActiveSupport::Notifications", "subscribed"),
    ("ActiveJob::Continuable", "step"),
    // rest-client: a verb given a block hands it the response and answers
    // the block's value (a 4xx/5xx does not raise then).
    ("RestClient", "get"),
    ("RestClient", "post"),
    ("RestClient", "put"),
    ("RestClient", "patch"),
    ("RestClient", "delete"),
    ("RestClient", "head"),
    ("RestClient", "options"),
];

/// The classes behind `Rails.application`, its `config` and `config.x`: open, so a name missing here answers untyped as before.
pub(crate) const OPEN_FRAMEWORK_RECEIVERS: &[&str] = &["Rails::Application", "Rails::FrameworkConfig", "Rails::FrameworkConfig::Custom"];

/// `config_for`, and each `config.<key> = config_for(:name)`, typed as the options object they answer: a key read on it
/// is then known to go through `method_missing`. Ingest lifts the value to `<key>__build`, or to one `<key>__from_<n>`
/// for each file that assigns the key.
pub(crate) fn register_config_for(classes: &mut HashMap<ClassId, ClassInfo>, app: &crate::app::App) {
    use crate::expr::{Expr, ExprNode, LValue};
    if !app.config_for_options {
        return;
    }
    // Nil too: an environment can have no section, or can leave the key unassigned.
    let options = Ty::Union { variants: vec![Ty::Class { id: ClassId(Symbol::from("ActiveSupport::OrderedOptions")), args: vec![].into() }, Ty::Nil].into() };
    let config = ClassId(Symbol::from("Rails::FrameworkConfig"));
    let custom = ClassId(Symbol::from("Rails::FrameworkConfig::Custom"));
    fn answers_options(e: &Expr) -> bool {
        crate::ingest::config_for::is_app_config_for(e, true)
            || matches!(&*e.node, ExprNode::Send { recv: Some(r), method, .. } if method.as_str() == "merge!" && answers_options(r))
    }
    fn assigned(e: &Expr, all: &mut bool) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node
            && name.as_str() == "__value"
        {
            *all &= answers_options(value);
        }
        e.node.for_each_child(&mut |c| assigned(c, all));
    }
    let mut keys: std::collections::BTreeMap<&str, bool> = Default::default();
    for m in app.rails_application.iter().flat_map(|c| c.methods()) {
        if let Some((key, _)) = m.name.as_str().split_once("__from_") {
            assigned(&m.body, keys.entry(key).or_insert(true));
        } else if let Some(key) = m.name.as_str().strip_suffix("__build").filter(|_| answers_options(&m.body)) {
            keys.insert(key, true);
        }
    }
    for key in keys.into_iter().filter_map(|(key, options)| options.then_some(key)) {
        classes.entry(config.clone()).or_default().instance_methods.insert(Symbol::from(key), options.clone());
        // Ingest lifts `config.x.<key>` as `x_<key>`, the name it also gives `config.x_<key>`.
        if let Some(key) = key.strip_prefix("x_") {
            classes.entry(custom.clone()).or_default().instance_methods.insert(Symbol::from(key), options.clone());
        }
    }
    classes.entry(config).or_default().instance_methods.insert(Symbol::from("x"), Ty::Class { id: custom, args: vec![].into() });
    classes.entry(ClassId(Symbol::from("Rails::Application"))).or_default().instance_methods.insert(Symbol::from("config_for"), options);
}

/// `Rails.application` and `Rails.application.config` (`Rails.configuration`), with what runtime/ruby/rails.rb answers
/// on them typed. Open, not closed: an app's config takes keys of its own, which ingest lifts and `lower::config_reader`
/// reads, and an application method the app adds (`class << Rails.application`) is its own.
fn register_application_surface(rails_cls: &mut ClassInfo, classes: &mut HashMap<ClassId, ClassInfo>) {
    let class = |name: &str| Ty::Class { id: ClassId(Symbol::from(name)), args: vec![].into() };
    let config = class("Rails::FrameworkConfig");
    rails_cls.class_methods.insert(Symbol::from("application"), class("Rails::Application"));
    rails_cls.class_methods.insert(Symbol::from("configuration"), config.clone());
    register_stdlib_class(classes, "Rails::Application", &[], &[("config", config), ("secret_key_base", Ty::Str)]);
    register_stdlib_class(classes, "Rails::FrameworkConfig", &[], &[
        ("action_dispatch", class("Rails::ActionDispatchOptions")),
        ("enable_reloading", Ty::Bool),
    ]);
    for name in OPEN_FRAMEWORK_RECEIVERS {
        classes.entry(ClassId(Symbol::from(*name))).or_default().open = true;
    }
    let rotations = class("ActiveSupport::Messages::RotationConfiguration");
    register_stdlib_class(classes, "Rails::ActionDispatchOptions", &[], &[
        ("cookies_rotations", rotations.clone()),
        ("signed_cookie_salt", Ty::Str),
        ("authenticated_encrypted_cookie_salt", Ty::Str),
    ]);
    let secrets = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    register_stdlib_class(classes, "ActiveSupport::Messages::RotationConfiguration", &[], &[
        ("rotate", Ty::Nil), ("signed", secrets.clone()), ("encrypted", secrets),
    ]);
    register_stdlib_class(classes, "ActiveSupport::KeyGenerator", &[("new", class("ActiveSupport::KeyGenerator"))], &[("generate_key", Ty::Str)]);
    register_stdlib_class(classes, "ActiveSupport::MessageEncryptor", &[("key_len", Ty::Int)], &[]);
    // Read as a module, not the runtime's class: only `key_len` is served, so an encryptor of the app's own (`.new(key)`) is reported.
    classes.entry(ClassId(Symbol::from("ActiveSupport::MessageEncryptor"))).or_default().is_module = true;
}

pub(crate) const ZIP_ERRORS: &[&str] = &[
    "Zip::Error", "Zip::CompressionMethodError", "Zip::DecompressionError", "Zip::DestinationExistsError",
    "Zip::DestinationFileExistsError", "Zip::EntryExistsError", "Zip::EntryNameError", "Zip::EntrySizeError",
];

fn register_stdlib_class(
    classes: &mut HashMap<ClassId, ClassInfo>,
    name: &str,
    class_methods: &[(&str, Ty)],
    instance_methods: &[(&str, Ty)],
) {
    let cls = classes.entry(ClassId(Symbol::from(name))).or_default();
    for (m, ty) in class_methods {
        cls.class_methods
            .entry(Symbol::from(*m))
            .or_insert_with(|| ty.clone());
    }
    for (m, ty) in instance_methods {
        cls.instance_methods
            .entry(Symbol::from(*m))
            .or_insert_with(|| ty.clone());
    }
}

/// The Errno classes CRuby defines on every POSIX platform that Spinel's
/// runtime (`lib/sp_exc.c`) defines too.
const ERRNO_CLASSES: &[&str] = &[
    "EPERM", "ENOENT", "ESRCH", "EINTR", "EIO", "ENXIO", "E2BIG", "ENOEXEC", "EBADF",
    "ECHILD", "EAGAIN", "EWOULDBLOCK", "ENOMEM", "EACCES", "EFAULT", "EBUSY", "EEXIST", "EXDEV", "ENODEV",
    "ENOTDIR", "EISDIR", "EINVAL", "ENFILE", "EMFILE", "ENOTTY", "EFBIG", "ENOSPC", "ESPIPE",
    "EROFS", "EMLINK", "EPIPE", "EDOM", "ERANGE", "EDEADLK", "ENAMETOOLONG", "ENOLCK",
    "ENOSYS", "ENOTEMPTY", "ELOOP", "ENOTSOCK", "EMSGSIZE", "EPROTOTYPE", "ENOPROTOOPT",
    "EPROTONOSUPPORT", "ENOTSUP", "EOPNOTSUPP", "EAFNOSUPPORT", "EADDRINUSE",
    "EADDRNOTAVAIL", "ENETDOWN", "ENETUNREACH", "ENETRESET", "ECONNABORTED", "ECONNRESET",
    "ENOBUFS", "EISCONN", "ENOTCONN", "ETIMEDOUT", "ECONNREFUSED", "EHOSTUNREACH",
    "EALREADY", "EINPROGRESS", "ESTALE", "EDQUOT", "ECANCELED", "EOVERFLOW", "EILSEQ",
];

/// The formats `Mime::Type` answers a predicate for (`runtime/ruby/mime.rb` SYMBOLS).
const MIME_PREDICATES: &[&str] = &["atom", "bmp", "css", "csv", "gif", "gzip", "html", "ics", "jpeg", "js", "json", "m4a", "md", "mp3", "mp4", "mpeg", "multipart_form", "ogg", "otf", "pdf", "png", "rss", "svg", "text", "tiff", "ttf", "turbo_stream", "url_encoded_form", "vcf", "vtt", "webm", "webp", "woff", "woff2", "xml", "yaml", "zip"];
