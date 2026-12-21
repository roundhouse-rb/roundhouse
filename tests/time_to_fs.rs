//! `Time#to_fs(:format)` → what the format is defined as
//! (`lower::time_current`).
//!
//! A hole we opened ourselves: analyze TYPES `to_fs` and the `direct`
//! URL-helper lowering EMITS it, while no target implements it. Rails
//! resolves it through `ActiveSupport::TimeFormats` — part strftime
//! strings, part lambdas, part whatever an app registered in an
//! initializer — and all of it is compile-time knowledge.
//!
//! The built-in strings are Rails' own table
//! (`activesupport/lib/active_support/time_formats.rb`), confirmed by
//! running each one: `Time.utc(2026,8,14,9,5,3).to_fs(:number)` →
//! `"20260814090503"`.

use roundhouse::expr::{Expr, ExprNode};
use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::App;

const EPOCH_INITIALIZER: &str =
    "Time::DATE_FORMATS[:epoch] = ->(time) { (time.to_f * 1000).to_i }\n";

/// A model whose one method body is `<expr>`, plus whatever extra files
/// the case needs.
fn app_with(body: &str, extra: Vec<(&str, &str)>) -> App {
    let mut tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = vec![(
        std::path::PathBuf::from("app/models/thing.rb"),
        format!("class Thing < ApplicationRecord\n  def stamp\n    {body}\n  end\nend\n")
            .as_bytes()
            .to_vec(),
    )]
    .into_iter()
    .collect();
    for (path, source) in extra {
        tree.insert(std::path::PathBuf::from(path), source.as_bytes().to_vec());
    }
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    app
}

/// The lowered body of `Thing#stamp`, rendered as source-ish text.
fn stamp(body: &str, extra: Vec<(&str, &str)>) -> String {
    let app = app_with(body, extra);
    let model = app.models.iter().find(|m| m.name.0.as_str() == "Thing").expect("Thing");
    for item in &model.body {
        if let roundhouse::dialect::ModelBodyItem::Method { method, .. } = item {
            if method.name.as_str() == "stamp" {
                return render(&method.body);
            }
        }
    }
    panic!("no stamp method");
}

fn render(e: &Expr) -> String {
    match &*e.node {
        ExprNode::Send { recv, method, args, .. } => {
            let recv = recv.as_ref().map(|r| format!("{}.", render(r))).unwrap_or_default();
            let args: Vec<String> = args.iter().map(render).collect();
            if args.is_empty() {
                format!("{recv}{}", method.as_str())
            } else {
                format!("{recv}{}({})", method.as_str(), args.join(", "))
            }
        }
        ExprNode::Lit { value } => match value {
            roundhouse::expr::Literal::Str { value } => format!("{value:?}"),
            roundhouse::expr::Literal::Sym { value } => format!(":{}", value.as_str()),
            other => format!("{other:?}"),
        },
        ExprNode::Ivar { name } => format!("@{}", name.as_str()),
        ExprNode::Var { name, .. } => name.as_str().to_string(),
        ExprNode::SelfRef => "self".to_string(),
        ExprNode::Const { path } => path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
        other => format!("{other:?}"),
    }
}

/// Rails' `:number` is `%Y%m%d%H%M%S` — the format campfire's
/// `direct :fresh_account_logo` cache-buster is built from.
#[test]
fn a_builtin_format_becomes_the_strftime_it_is_defined_as() {
    assert_eq!(
        stamp("created_at.to_fs(:number)", vec![]),
        "created_at.strftime(\"%Y%m%d%H%M%S\")"
    );
}

/// `:db` is the one format `TimeWithZone#to_fs` renders in UTC
/// (`utc.to_fs(format)`), whatever the app's zone, so the text is the
/// one the database stores.
#[test]
fn db_renders_in_utc() {
    assert_eq!(
        stamp("created_at.to_fs(:db)", vec![]),
        "created_at.getutc.strftime(\"%Y-%m-%d %H:%M:%S\")"
    );
}

/// A Date has its own table: `:db` is the date alone, and there is no
/// `getutc` to call on one (`Date.new(2026, 1, 2).to_fs(:db)` →
/// `"2026-01-02"`).
#[test]
fn a_date_takes_the_date_formats() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.date \"due_on\"
  end
end
";
    assert_eq!(
        stamp("due_on.to_fs(:db)", vec![("db/schema.rb", schema)]),
        "due_on.strftime(\"%Y-%m-%d\")"
    );
    assert_eq!(
        stamp("due_on.to_fs(:number)", vec![("db/schema.rb", schema)]),
        "due_on.strftime(\"%Y%m%d\")"
    );
}

/// Fixture ERB is never analyzed, so a Date there is known by how it
/// is spelled; and only a TimeWithZone converts to UTC, a plain Time
/// formats in its own offset (`Time.new(2026,1,2,0,30,0,"+02:00")
/// .to_fs(:db)` → `"2026-01-02 00:30:00"`).
#[test]
fn an_untyped_receiver_is_known_by_its_spelling() {
    // (`render` spells a bare constant receiver as its node.)
    assert!(stamp("Date.today.to_fs(:db)", vec![]).ends_with(".today.strftime(\"%Y-%m-%d\")"));
    assert!(stamp("2.days.ago.to_date.to_fs(:db)", vec![]).ends_with(".ago.to_date.strftime(\"%Y-%m-%d\")"));
    assert!(stamp("Time.now.to_fs(:db)", vec![]).ends_with(".now.strftime(\"%Y-%m-%d %H:%M:%S\")"));
    // A Date moved by hours is a time; by days, still a Date.
    assert!(stamp("(Date.today + 12.hours).to_fs(:db)", vec![]).ends_with(".getutc.strftime(\"%Y-%m-%d %H:%M:%S\")"));
    assert!(stamp("(Date.today + 2.days).to_fs(:db)", vec![]).ends_with(".strftime(\"%Y-%m-%d\")"));
    // A DateTime formats in its own offset, as a plain Time does.
    let datetime = stamp("DateTime.iso8601(\"2026-01-02T00:30:00+02:00\").to_fs(:db)", vec![]);
    assert!(!datetime.contains("getutc") && datetime.ends_with(".strftime(\"%Y-%m-%d %H:%M:%S\")"), "{datetime}");
    let current = stamp("Time.current.to_fs(:db)", vec![]);
    assert!(current.ends_with(".getutc.strftime(\"%Y-%m-%d %H:%M:%S\")"), "{current}");
}

/// `to_formatted_s` is `to_fs`' older spelling, and Rails still ships
/// both names for the same method.
#[test]
fn the_older_spelling_lowers_identically() {
    assert_eq!(
        stamp("created_at.to_formatted_s(:number)", vec![]),
        "created_at.strftime(\"%Y%m%d%H%M%S\")"
    );
}

/// Two of Rails' entries are one-line lambdas over a method the
/// pipeline already handles, so they cost a rename, not a format.
/// `:iso8601` on a time-valued receiver lands on `to_rfc3339`. A
/// receiver that is not a time keeps `iso8601`.
#[test]
fn the_lambda_builtins_that_are_just_a_method_become_that_method() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.datetime \"created_at\"
    t.string \"name\"
  end
end
";
    assert_eq!(
        stamp("created_at.to_fs(:iso8601)", vec![("db/schema.rb", schema)]),
        "created_at.to_rfc3339"
    );
    assert_eq!(
        stamp("name.to_fs(:iso8601)", vec![("db/schema.rb", schema)]),
        "name.iso8601"
    );
    assert_eq!(stamp("created_at.to_fs(:rfc2822)", vec![]), "created_at.rfc2822");
}

/// `ActiveSupport::TimeFormats.register` is the CURRENT spelling —
/// `Time::DATE_FORMATS[…]=` carries a `deprecate_constant` on Rails
/// main pointing at it. An app moving to the new API must not silently
/// lose its format, which would mean falling back to `to_s`.
#[test]
fn the_register_spelling_is_read_too() {
    assert_eq!(
        stamp(
            "created_at.to_fs(:epoch)",
            vec![(
                "config/initializers/time_formats.rb",
                "ActiveSupport::TimeFormats.register(:epoch, ->(time) { time.to_i })\n"
            )]
        ),
        "created_at.to_i.to_s"
    );
}

/// A registered format can be a plain strftime string — the form Rails'
/// own docs lead with (`register(:month_and_year, '%B %Y')`).
#[test]
fn a_registered_string_format_is_a_strftime_string() {
    assert_eq!(
        stamp(
            "created_at.to_fs(:month_and_year)",
            vec![(
                "config/initializers/time_formats.rb",
                "ActiveSupport::TimeFormats.register(:month_and_year, \"%B %Y\")\n"
            )]
        ),
        "created_at.strftime(\"%B %Y\")"
    );
}

/// An app-defined format is the lambda from its initializer, inlined
/// with the receiver substituted for the parameter — campfire's
/// `:epoch`, the millisecond stamp its message list sorts by.
#[test]
fn an_app_defined_format_inlines_its_initializer_lambda() {
    assert_eq!(
        stamp(
            "created_at.to_fs(:epoch)",
            vec![("config/initializers/time_formats.rb", EPOCH_INITIALIZER)]
        ),
        "created_at.to_f.*(Int { value: 1000 }).to_i.to_s"
    );
}

/// The app's definition wins over a built-in of the same name, as it
/// does in Rails — the initializer assigns into that very hash.
#[test]
fn an_app_definition_overrides_a_builtin_of_the_same_name() {
    assert_eq!(
        stamp(
            "created_at.to_fs(:number)",
            vec![(
                "config/initializers/time_formats.rb",
                "Time::DATE_FORMATS[:number] = ->(t) { t.to_i }\n"
            )]
        ),
        "created_at.to_i.to_s"
    );
}

/// An unmeasured format is LEFT ALONE, loudly. Rails' own fallback is
/// `to_s`, and emitting that would render a readable date where the app
/// asked for a format — "we do not know this format" is not the same
/// fact as "Rails does not know it".
///
/// `:long_ordinal` is Rails' own, and still declines: its lambda
/// interpolates an ordinalized day into the format string.
#[test]
fn an_unknown_format_declines_rather_than_falling_back_to_to_s() {
    assert_eq!(
        stamp("created_at.to_fs(:long_ordinal)", vec![]),
        "created_at.to_fs(:long_ordinal)"
    );
    assert_eq!(
        stamp("created_at.to_fs(:nope)", vec![]),
        "created_at.to_fs(:nope)"
    );
}

/// `:rfc822` is a lambda in Rails whose interpolated
/// `formatted_offset(false)` is what `%z` writes: ActiveSupport 8.1.4.1
/// gives `"Thu, 01 Jan 1970 00:00:00 +0000"` for `Time.at(0).utc`, the
/// format `rfc822` itself lowers to (#2709).
#[test]
fn the_rfc822_format_is_the_strftime_rfc822_lowers_to() {
    assert_eq!(
        stamp("created_at.to_fs(:rfc822)", vec![]),
        "created_at.strftime(\"%a, %d %b %Y %H:%M:%S %z\")"
    );
}

/// A bare `to_fs` is `to_fs(:default)`, and with no `:default` of the
/// app's that is `to_s`, as ActiveSupport answers (#2709).
#[test]
fn the_no_argument_form_and_the_default_format_are_to_s() {
    assert_eq!(stamp("created_at.to_fs", vec![("db/schema.rb", STAMPED)]), "created_at.to_s");
    assert_eq!(stamp("created_at.to_fs(:default)", vec![("db/schema.rb", STAMPED)]), "created_at.to_s");
}

/// A `things` table whose `created_at` is a datetime that is never nil.
const STAMPED: &str = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.datetime \"created_at\", null: false
  end
end
";

/// An app's `:default` registration is what a bare `to_fs` answers:
/// with `Time::DATE_FORMATS[:default] = "%Y"`, ActiveSupport 8.1.4.1
/// gives `"1970"` for `Time.at(0).utc.to_fs` (#2709).
#[test]
fn the_no_argument_form_reads_the_apps_default_format() {
    assert_eq!(
        stamp(
            "created_at.to_fs",
            vec![("db/schema.rb", STAMPED), ("config/initializers/time_formats.rb", "Time::DATE_FORMATS[:default] = \"%Y\"\n")]
        ),
        "created_at.strftime(\"%Y\")"
    );
}

/// A Date's bare `to_fs` is its `to_s` too: `Date::DATE_FORMATS` has no
/// `:default`, and ActiveSupport 8.1.4.1 gives `"2026-01-02"` for
/// `Date.new(2026, 1, 2).to_fs` (#2709).
#[test]
fn a_dates_no_argument_form_is_to_s() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.date \"due_on\", null: false
  end
end
";
    assert_eq!(stamp("due_on.to_fs", vec![("db/schema.rb", schema)]), "due_on.to_s");
}

/// `Date::DATE_FORMATS` is a registry of its own: an initializer's
/// `Time::DATE_FORMATS[:default] = "%Y"` leaves a Date's bare `to_fs` its
/// `to_s` (ActiveSupport 8.1.4.1: `"2026-01-02"`, not `"2026"`).
#[test]
fn a_time_registration_leaves_a_dates_default_alone() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.date \"due_on\", null: false
  end
end
";
    assert_eq!(
        stamp(
            "due_on.to_fs",
            vec![
                ("db/schema.rb", schema),
                ("config/initializers/time_formats.rb", "Time::DATE_FORMATS[:default] = \"%Y\"\n"),
            ]
        ),
        "due_on.to_s"
    );
}

/// A nullable datetime column may read nil, and `nil.to_fs` raises
/// (ActiveSupport 8.1.4.1: NoMethodError for both spellings), where
/// `nil.to_s` answers `""`. Neither form becomes `to_s`.
#[test]
fn a_nilable_times_default_is_not_to_s() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.datetime \"ends_at\"
  end
end
";
    for call in ["ends_at.to_fs", "ends_at.to_fs(:default)", "ends_at.to_formatted_s"] {
        assert_eq!(stamp(call, vec![("db/schema.rb", schema)]), call);
    }
}

/// Fixture ERB is never analyzed, so an untyped receiver not spelled as
/// a time may have a `to_fs` of its own, and its bare call stays.
#[test]
fn an_untyped_fixture_receivers_bare_to_fs_is_left_alone() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.string \"a\"
    t.string \"b\"
  end
end
";
    let fixture = "\
one:
  a: <%= Badge.new.to_fs %>
  b: <%= Badge.new.to_formatted_s %>
";
    let badge = "class Badge\n  def to_fs\n    \"badge\"\n  end\n  alias to_formatted_s to_fs\nend\n";
    let app = app_with("1", vec![("db/schema.rb", schema), ("test/fixtures/things.yml", fixture), ("app/models/badge.rb", badge)]);
    let things = app.fixtures.iter().find(|f| f.name.as_str() == "things").expect("things fixture");
    let one = &things.records[&roundhouse::ident::Symbol::from("one")];
    for (column, method) in [("a", "to_fs"), ("b", "to_formatted_s")] {
        let roundhouse::dialect::FixtureValue::Ruby(e) = &one[&roundhouse::ident::Symbol::from(column)] else {
            panic!("{column} is not ERB")
        };
        assert_eq!(render(e), format!("Badge.new.{method}"));
    }
}

/// A bare `to_fs` on `self`, or on a value of another type, is that
/// class's own `to_fs`, not a time's.
#[test]
fn a_bare_to_fs_on_self_or_another_type_is_left_alone() {
    assert_eq!(stamp("self.to_fs", vec![]), "self.to_fs");
    assert_eq!(stamp("self.to_formatted_s", vec![]), "self.to_formatted_s");
    assert_eq!(stamp("Thing.new.to_fs", vec![]), "Thing.new.to_fs");
}

/// `Date::DATE_FORMATS[:default] = "%Y"` is the Date's own table, which
/// a Date's `to_fs` reads (ActiveSupport 8.1.4.1: `"2026"`, where `to_s`
/// is `"2026-01-02"`). It is not lowered, so the call stays as written.
#[test]
fn a_date_registry_format_keeps_a_dates_call_as_written() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.date \"due_on\"
  end
end
";
    let init = ("config/initializers/date_formats.rb", "Date::DATE_FORMATS[:default] = \"%Y\"\n");
    assert_eq!(stamp("due_on.to_fs", vec![("db/schema.rb", schema), init]), "due_on.to_fs");
    assert_eq!(stamp("due_on.to_fs(:default)", vec![("db/schema.rb", schema), init]), "due_on.to_fs(:default)");
    let rooted = ("config/initializers/date_formats.rb", "::Date::DATE_FORMATS[:default] = \"%Y\"\n");
    assert_eq!(stamp("due_on.to_fs", vec![("db/schema.rb", schema), rooted]), "due_on.to_fs");
}

/// A `typed_store` attribute declared `date` is typed as a Time, so its
/// bare `to_fs` stays as written rather than taking the Time table's
/// `:default` (ActiveSupport 8.1.4.1 gives a Date `"2026-01-02"` with
/// `Time::DATE_FORMATS[:default] = "%Y"`). One declared `time` still does.
#[test]
fn a_typed_store_dates_bare_to_fs_is_kept_as_written() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.text \"settings\"
  end
end
";
    let model = |body: &str| {
        format!(
            "class Thing < ApplicationRecord\n  typed_store :settings do |s|\n    s.date :starts_on\n    s.time :starts_at\n  end\n\n  def stamp\n    {body}\n  end\nend\n"
        )
    };
    let init = ("config/initializers/time_formats.rb", "Time::DATE_FORMATS[:default] = \"%Y\"\n");
    let date = model("starts_on.to_fs");
    let time = model("starts_at.to_fs");
    let on_date = stamp("", vec![("db/schema.rb", schema), ("app/models/thing.rb", &date), init]);
    let on_time = stamp("", vec![("db/schema.rb", schema), ("app/models/thing.rb", &time), init]);
    assert!(on_date.ends_with("starts_on.to_fs"), "{on_date}");
    assert!(on_time.ends_with("starts_at.strftime(\"%Y\")"), "{on_time}");
}

/// The one place `to_fs` is emitted BY US rather than written by the
/// app: a `direct` helper's query value. Those bodies are synthesized
/// during route lowering, after the post-analyze hook has run, so they
/// take the rewrite on their own way out.
#[test]
fn a_direct_helpers_body_is_lowered_too() {
    let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = vec![
        (
            std::path::PathBuf::from("config/routes.rb"),
            b"Rails.application.routes.draw do\n  resources :things, only: :show\n  \
              direct :fresh_thing do |thing, options|\n    \
              route_for :thing, thing, v: thing.updated_at.to_fs(:number)\n  end\nend\n"
                .to_vec(),
        ),
        (
            std::path::PathBuf::from("app/models/thing.rb"),
            b"class Thing < ApplicationRecord\nend\n".to_vec(),
        ),
    ]
    .into_iter()
    .collect();
    let app = ingest_app_from_tree(tree).expect("ingest");
    let funcs = roundhouse::lower::routes_to_library::lower_routes_to_library_functions(&app);
    let f = funcs
        .iter()
        .find(|f| f.name.as_str() == "fresh_thing_path")
        .expect("fresh_thing_path");
    let body = format!("{:?}", f.body);
    assert!(body.contains("strftime"), "expected the format expanded, got: {body}");
    assert!(!body.contains("to_fs"), "expected no surviving to_fs, got: {body}");
}

/// Fixture ERB is never analyzed, so a preamble local's Date-ness flows
/// in evaluation order: a read takes the binding it sees, and any later
/// write of something else — direct, nested in another assignment's
/// value, or destructured — makes it a time again for what follows.
#[test]
fn a_fixture_local_is_a_date_until_rebound() {
    let schema = "\
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table \"things\", force: :cascade do |t|
    t.string \"a\"
    t.string \"b\"
    t.string \"c\"
    t.string \"d\"
  end
end
";
    let fixture = "\
<% a = Date.new(2026, 1, 2) %>
<% early = a.to_fs(:db) %>
<% a = Time.utc(2026, 1, 2, 12, 30) %>
<% b = Date.new(2026, 1, 2) %>
<% other = (b = Time.utc(2026, 1, 2, 12, 30)) %>
<% c = Date.new(2026, 1, 2) %>
<% c, more = [Time.utc(2026, 1, 2, 12, 30), 1] %>
<% d = Date.new(2026, 1, 2) %>
one:
  a: <%= a.to_fs(:db) %>
  b: <%= b.to_fs(:db) %>
  c: <%= c.to_fs(:db) %>
  d: <%= d.to_fs(:db) %>
";
    let app = app_with("1", vec![("db/schema.rb", schema), ("test/fixtures/things.yml", fixture)]);
    let things = app.fixtures.iter().find(|f| f.name.as_str() == "things").expect("things fixture");
    let shown = |e: &Expr| format!("{e:?}");
    const DATE: &str = "\"%Y-%m-%d\"";
    const TIME: &str = "\"%Y-%m-%d %H:%M:%S\"";
    let early = things.preamble.iter().map(shown).find(|s| s.contains("early")).expect("early");
    assert!(early.contains(DATE) && !early.contains("getutc"), "the read before `a` is rebound is a Date: {early}");
    let one = &things.records[&roundhouse::ident::Symbol::from("one")];
    for (column, want_time) in [("a", true), ("b", true), ("c", true), ("d", false)] {
        let roundhouse::dialect::FixtureValue::Ruby(e) = &one[&roundhouse::ident::Symbol::from(column)] else {
            panic!("{column} is not ERB")
        };
        let text = shown(e);
        if want_time {
            assert!(text.contains(TIME), "{column} was rebound to a time: {text}");
        } else {
            assert!(text.contains(DATE) && !text.contains("getutc"), "{column} is still a Date: {text}");
        }
    }
}
