//! Time-vocabulary grounding: the Rails-isms on a `Time` that no
//! target's `Time` answers — `Time.current`, `httpdate`, and `to_fs`.
//!
//! Plain Ruby has no `Time.current` — the Rails-ism is as undefined on
//! the CRuby tree as under spinel AOT, just lazily so. Rails answers it
//! as `Time.zone.now`, so the Ruby family and Spinel, whose runtime
//! carries the app's zone and the test clock, ground it to
//! `ActiveSupport.now`; every other target to `Time.now.utc`, which is
//! the same only for an app that runs UTC.
//! Grounding it here keeps `Time` un-reopened (built-in reopening in
//! the shared runtime is off-limits) and lands on vocabulary every
//! emitter already speaks: all target families handle `Time.now` and a
//! zero-arg `.utc`, while only the ruby family ever knew `current`.
//!
//! Runs post-analyze (with `apply_blank_lowering`, see
//! `apply_post_analyze_lowerings`): the rewrite is shape-directed, not
//! type-directed, but rewriting after the analyzer means `Time.current`
//! stays typeable as a registered class method and the new nodes can be
//! stamped from the types analyze already assigned. No residue policy —
//! the match (`Time.current`, zero args, no block) is unconditional and
//! the rewrite total, so there is no diagnostic to return.
//!
//! View bodies are deliberately not walked — same carve-out as the
//! blank pass: the view pipeline still applies the ruby-family emit
//! copy of this rewrite (`emit::ruby::library::apply_time_current_
//! lowering`) to lowered view classes, and rejoins the shared home when
//! views migrate. Test-module and fixture bodies are not walked either
//! (they run on CRuby; extendable when a strict-target test lane needs
//! it).
//!
//! ## `to_fs(:format)`
//!
//! `to_fs` is a hole we opened ourselves: `analyze::body::send`
//! TYPES it (Str) and `routes_to_library::direct` EMITS
//! `updated_at.to_fs(:number)` into every `direct`-generated URL
//! helper, while no target implements it — so campfire's sign-in page
//! raised on `fresh_account_logo_path` and its message list raised
//! inside a `rescue Exception` that hid the cause.
//!
//! Rails resolves it through `ActiveSupport::TimeFormats`, a table of
//! strftime strings and lambdas, and its whole body is:
//!
//! ```ruby
//! formatter.respond_to?(:call) ? formatter.call(self).to_s : strftime(formatter)
//! ```
//!
//! Every part of that is compile-time knowledge, so it expands here
//! rather than becoming a runtime method on nine `Time`s: a string
//! format becomes the `strftime` every emitter already speaks, and a
//! lambda inlines its body with the receiver substituted. The trailing
//! `.to_s` on the call arm is Rails', and it is what makes campfire's
//! Integer-returning `:epoch` agree with the `Str` the analyzer types
//! this call as.
//!
//! An app's own formats come from the initializer scan
//! (`App::time_formats`) in both spellings Rails accepts — the current
//! `ActiveSupport::TimeFormats.register(:name, fmt)` and the
//! DEPRECATED `Time::DATE_FORMATS[:name] = fmt` that campfire still
//! writes — and win over a built-in of the same name, because
//! `register` merges into that very table.
//!
//! An unrecognized format DECLINES, loudly. Rails' own fallback is
//! `to_s`, and emitting that would be the worst outcome available: "we
//! do not know this format" is not the same fact as "Rails does not
//! know it", and the two disagree exactly when an app defines a format
//! somewhere the initializer scan did not look.

use std::collections::{BTreeMap, BTreeSet};

use crate::app::App;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

/// App-defined `to_fs` formats, as the lowering consults them: the Time
/// registry's formats, the names the Date registry holds, and the
/// `typed_store` attributes declared `date` (typed `Time`, read as Dates).
pub(crate) struct TimeFormats<'a> {
    pub(crate) time: &'a BTreeMap<Symbol, crate::app::TimeFormat>,
    pub(crate) date_names: &'a BTreeSet<Symbol>,
    pub(crate) store_dates: &'a BTreeSet<Symbol>,
    /// Whether the tables are the app's. Without them, `:default` may be
    /// the app's own, so it is not read.
    pub(crate) from_app: bool,
}

/// The app's formats are out of reach (a lifted attribute default):
/// Rails' built-ins only, and `:default` is left as written.
impl Default for TimeFormats<'_> {
    fn default() -> Self {
        const TIME: &BTreeMap<Symbol, crate::app::TimeFormat> = &BTreeMap::new();
        const NAMES: &BTreeSet<Symbol> = &BTreeSet::new();
        TimeFormats { time: TIME, date_names: NAMES, store_dates: NAMES, from_app: false }
    }
}

impl<'a> TimeFormats<'a> {
    pub(crate) fn of(app: &'a App) -> Self {
        TimeFormats { time: &app.time_formats, date_names: &app.date_format_names, store_dates: &app.typed_store_date_attrs, from_app: true }
    }
}

/// The tables `TimeFormats` borrows, moved out of the app while a walk
/// holds it mutably, and put back by `restore`.
pub(crate) struct TakenFormats {
    time: BTreeMap<Symbol, crate::app::TimeFormat>,
    date_names: BTreeSet<Symbol>,
    store_dates: BTreeSet<Symbol>,
}

impl TakenFormats {
    pub(crate) fn take(app: &mut App) -> Self {
        // A `typed_store` declaration is read here, from the model body,
        // because its accessor is typed `Time` for `date` and `time` alike.
        let mut store_dates = std::mem::take(&mut app.typed_store_date_attrs);
        for model in &app.models {
            for (_, attrs) in super::typed_store::typed_store_decls(&model.body) {
                store_dates.extend(attrs.into_iter().filter(|a| a.decl_ty.as_str() == "date" && !a.is_array).map(|a| a.name));
            }
        }
        TakenFormats {
            time: std::mem::take(&mut app.time_formats),
            date_names: std::mem::take(&mut app.date_format_names),
            store_dates,
        }
    }

    pub(crate) fn formats(&self) -> TimeFormats<'_> {
        TimeFormats { time: &self.time, date_names: &self.date_names, store_dates: &self.store_dates, from_app: true }
    }

    pub(crate) fn restore(self, app: &mut App) {
        app.time_formats = self.time;
        app.date_format_names = self.date_names;
        app.typed_store_date_attrs = self.store_dates;
    }
}

/// Rewrite `Time.current` sends across every app body the post-analyze
/// hook owns (models, library classes, controllers, seeds — not views).
pub fn apply_time_current_lowering(app: &mut App) {
    let taken = TakenFormats::take(app);
    let formats = taken.formats();
    super::for_each_hook_body(app, &mut |body| rewrite_time_current(body, &formats, false));
    // TEST BODIES TOO, for the reason the `to_fs` note above gives: it
    // is a hole we opened ourselves, and a test body reaches it the
    // same way an app body does — campfire's
    // `rooms/refreshes_controller_test` asserts against
    // `message.created_at.to_fs(:number)`, the exact spelling
    // `routes_to_library::direct` emits into the URL it is checking.
    // Both halves of this pass expand into vocabulary every target
    // already speaks (`Time.now.utc`, `strftime`), so nothing here
    // leans on a CRuby overlay the strict-target test lanes lack.
    super::for_each_test_body(app, &mut |body| rewrite_time_current(body, &formats, false));
    taken.restore(app);
}

/// `Time.current` → `Time.now.utc`, in place, recursively. The original
/// `Time` const node moves into the new tree (keeping its stamped type),
/// the synthesized `now` send takes the site's own type (`Time.now` and
/// `Time.current` type identically), and the outer expr keeps its type.
/// Also the implementation behind the ruby emitter's view-pipeline copy.
/// `zoned`: the target's runtime has `ActiveSupport.now` (the Ruby family and Spinel).
pub(crate) fn rewrite_time_current(expr: &mut Expr, formats: &TimeFormats, zoned: bool) {
    expr.node
        .for_each_child_mut(&mut |c| rewrite_time_current(c, formats, zoned));
    rewrite_node(expr, formats, zoned);
}

pub(crate) fn rewrite_node(expr: &mut Expr, formats: &TimeFormats, zoned: bool) {
    rewrite_node_inner(expr, formats, zoned);
    // `Time.current` and `to_fs(:iso8601)` just became `Time.now.utc` and
    // zero-arg `iso8601`. Crystal's spelling is applied here so every
    // caller of this function (hooks, tests, route helpers, view classes)
    // lands on one form.
    super::time_calendar::ground_crystal_time_bridge(expr);
}

fn rewrite_node_inner(expr: &mut Expr, formats: &TimeFormats, zoned: bool) {
    let is_target = matches!(
        &*expr.node,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "current"
                && args.is_empty()
                && matches!(&*r.node,
                    ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Time")
    );
    // Rails' `Time.current` is `Time.zone.now`: the app's `config.time_zone`, and the clock `travel_to` moves.
    if is_target && zoned {
        let mut recv = Expr::new(expr.span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] });
        recv.ty = Some(Ty::Class { id: crate::ident::ClassId(Symbol::from("ActiveSupport")), args: vec![].into() });
        *expr.node = ExprNode::Send { recv: Some(recv), method: Symbol::from("now"), args: vec![], block: None, parenthesized: false };
        expr.ty = Some(Ty::Time);
        return;
    }
    if is_target {
        let span = expr.span;
        let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
        let ExprNode::Send { recv: Some(time_const), .. } = node else { unreachable!() };
        let mut now = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(time_const),
                method: Symbol::from("now"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        now.ty = expr.ty.clone();
        *expr.node = ExprNode::Send {
            recv: Some(now),
            method: Symbol::from("utc"),
            args: vec![],
            block: None,
            parenthesized: false,
        };
        return;
    }
    // `t.httpdate` — stdlib-`time` sugar neither the CRuby tree
    // (without a `require "time"`) nor AOT targets know. Ground to
    // its definition: `t.getutc.strftime("%a, %d %b %Y %H:%M:%S
    // GMT")` — `getutc`, not `utc`, which mutates its receiver.
    // Shape-directed on the zero-arg name; `httpdate` is
    // Time-specific vocabulary.
    //
    // `t.rfc822` / `t.rfc2822` the same way, without the `getutc`: on Rails' app times (a TimeWithZone) it is
    // `to_fs(:rfc822)`, `"%a, %d %b %Y %H:%M:%S %z"` in the app's zone, and the runtime presents a record's time in
    // that zone already. lobsters (Central Time) stamps every RSS item's `pubDate` this way.
    let format = match &*expr.node {
        ExprNode::Send { recv: Some(_), method, args, block: None, .. } if args.is_empty() => {
            match method.as_str() {
                "httpdate" => Some("%a, %d %b %Y %H:%M:%S GMT"),
                "rfc822" | "rfc2822" => Some("%a, %d %b %Y %H:%M:%S %z"),
                _ => None,
            }
        }
        _ => None,
    };
    if let Some(format) = format {
        let span = expr.span;
        let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
        let ExprNode::Send { recv: Some(t), method, .. } = node else { unreachable!() };
        if method.as_str() != "httpdate" {
            *expr.node = strftime_call(t, format, span);
            return;
        }
        // Built after analysis, so typed here: `getutc` answers a Time
        // for any time the receiver is, and stays gradual on an untyped
        // receiver (`1.hour.from_now`). Untyped, it read to the
        // post-lowering diagnostics as a method nothing defines.
        let getutc_ty = match t.ty.as_ref() {
            None | Some(Ty::Var { .. }) => None,
            Some(Ty::Untyped) => Some(Ty::Untyped),
            Some(_) => Some(Ty::Time),
        };
        let mut getutc = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(t),
                method: Symbol::from("getutc"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        getutc.ty = getutc_ty;
        let fmt = Expr::new(
            span,
            ExprNode::Lit {
                value: crate::expr::Literal::Str { value: format.into() },
            },
        );
        *expr.node = ExprNode::Send {
            recv: Some(getutc),
            method: Symbol::from("strftime"),
            args: vec![fmt],
            block: None,
            parenthesized: true,
        };
        return;
    }
    rewrite_to_fs(expr, formats);
}

/// Rails' built-in formats, from `ActiveSupport::TimeFormats`' own
/// table (`activesupport/lib/active_support/time_formats.rb`) and
/// confirmed by running each one.
///
/// `Strftime` covers the entries Rails stores as plain strings.
/// `Method` covers two it stores as one-line lambdas over a method the
/// pipeline already handles — `->(time) { time.iso8601 }` and
/// `->(time) { time.rfc2822 }` — so they cost a rename, not a format.
///
/// The rest of the table is deliberately absent, each for a reason:
/// `:usec` / `:nsec` / `:inspect` need `%6N` / `%9N`, which our
/// per-target strftime mappings do not all carry, and `:long_ordinal`
/// is a lambda that interpolates an ordinalized day into the format
/// string. They decline, and say so, rather than shipping a rendering
/// nobody measured. (`:rfc822` is a lambda too, but the offset it
/// interpolates is `%z`, the format `rfc822` itself lowers to.)
enum Builtin {
    Strftime(&'static str),
    /// `:db`, the one format `TimeWithZone#to_fs` renders in UTC
    /// (`if format == :db then utc.to_fs(format)`). An app's times are
    /// TimeWithZones (`Time.current`, `from_now`, a record's columns),
    /// so a non-UTC app's `:db` text is the UTC one, the text its
    /// database stores. `getutc`, not `utc`, which mutates.
    UtcStrftime(&'static str),
    Method(&'static str),
}

fn builtin_time_format(name: &str) -> Option<Builtin> {
    Some(match name {
        "db" => Builtin::UtcStrftime("%Y-%m-%d %H:%M:%S"),
        "number" => Builtin::Strftime("%Y%m%d%H%M%S"),
        "time" => Builtin::Strftime("%H:%M"),
        "short" => Builtin::Strftime("%d %b %H:%M"),
        "long" => Builtin::Strftime("%B %d, %Y %H:%M"),
        // A lambda in Rails, `"%a, %d %b %Y %H:%M:%S #{time.formatted_offset(false)}"`: the offset it interpolates is
        // what `%z` writes, and `rfc822` already lowers to this format (#2709).
        "rfc822" => Builtin::Strftime("%a, %d %b %Y %H:%M:%S %z"),
        "iso8601" => Builtin::Method("iso8601"),
        "rfc2822" => Builtin::Method("rfc2822"),
        _ => return None,
    })
}

/// A receiver that is a Date: typed one, or spelled as one — a `Date`
/// constructor, a `to_date`, or a Date moved by whole days. (`fused`
/// also asks this of a fixture preamble's assignments, to type the
/// locals they bind.)
pub(crate) fn is_date_receiver(recv: &Expr) -> bool {
    if matches!(recv.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Date)) {
        return true;
    }
    let ExprNode::Send { recv: Some(r), method, .. } = &*recv.node else { return false };
    match method.as_str() {
        "to_date" => true,
        "today" | "current" | "yesterday" | "tomorrow" | "new" | "civil" | "parse" | "iso8601" => {
            matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).eq(["Date"]))
        }
        // `Date + 1` and `Date + 2.days` stay Dates; `Date + 12.hours`
        // is a time in ActiveSupport, and so is anything not known whole.
        "+" | "-" => {
            let ExprNode::Send { args, .. } = &*recv.node else { return false };
            matches!(args.as_slice(), [operand] if is_whole_days(operand)) && is_date_receiver(r)
        }
        "next_day" | "prev_day" | "next_month" | "prev_month" | "next_year" | "prev_year"
        | "beginning_of_month" | "end_of_month" | "beginning_of_week" | "end_of_week" => is_date_receiver(r),
        _ => false,
    }
}

/// An amount a Date moves by and stays a Date: an Integer literal, or a
/// day-or-longer Duration (`2.days`, and its lowered spelling
/// `ActiveSupport::Duration.days(2)`).
fn is_whole_days(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { value: crate::expr::Literal::Int { .. } } => true,
        ExprNode::Send { method, .. } => matches!(
            method.as_str(),
            "day" | "days" | "week" | "weeks" | "fortnight" | "fortnights" | "month" | "months" | "year" | "years"
        ),
        _ => false,
    }
}

/// A plain `Time`, not a TimeWithZone: built by the `Time` class's own
/// constructors (`Time.now`, `Time.new(…)`, `Time.at(…)`), which Rails
/// leaves unzoned. `Time.current` and `Time.zone.now` are zoned.
///
/// A DateTime is never zoned either: `DateTime#to_fs` formats in its
/// own offset, so a `DateTime` constructor or a `to_datetime` is plain.
fn is_plain_time_receiver(recv: &Expr) -> bool {
    let ExprNode::Send { recv: Some(r), method, .. } = &*recv.node else { return false };
    if method.as_str() == "to_datetime" {
        return true;
    }
    let class = match &*r.node {
        ExprNode::Const { path } if path.len() == 1 => path[0].as_str(),
        _ => return false,
    };
    match class {
        "Time" => matches!(method.as_str(), "now" | "new" | "at" | "local" | "mktime" | "utc" | "gm"),
        "DateTime" => matches!(method.as_str(), "now" | "new" | "civil" | "parse" | "iso8601" | "strptime" | "rfc3339" | "xmlschema"),
        _ => false,
    }
}

/// Rails' `Date::DATE_FORMATS` (activesupport 8.1.4,
/// `core_ext/date/conversions.rb`), confirmed by running each one:
/// `Date.new(2026, 1, 2).to_fs(:db)` → `"2026-01-02"`. `:long_ordinal`
/// declines as it does for a time; `:iso8601` is `Date#iso8601`.
fn builtin_date_format(name: &str) -> Option<Builtin> {
    Some(match name {
        "db" => Builtin::Strftime("%Y-%m-%d"),
        "number" => Builtin::Strftime("%Y%m%d"),
        "short" => Builtin::Strftime("%d %b"),
        "long" => Builtin::Strftime("%B %d, %Y"),
        "rfc822" | "rfc2822" => Builtin::Strftime("%d %b %Y"),
        "iso8601" => Builtin::Method("iso8601"),
        _ => return None,
    })
}

/// `<time>.strftime("<fmt>")`.
fn strftime_call(recv: Expr, fmt: &str, span: crate::span::Span) -> ExprNode {
    ExprNode::Send {
        recv: Some(recv),
        method: Symbol::from("strftime"),
        args: vec![Expr::new(
            span,
            ExprNode::Lit { value: crate::expr::Literal::Str { value: fmt.to_string() } },
        )],
        block: None,
        parenthesized: true,
    }
}

/// `<time>.to_fs(:format)` / `to_formatted_s(:format)` → what the format
/// is defined as. See the header for why an unknown one declines.
/// A receiver known to be a Time or a Date: typed one (maybe nil), or,
/// untyped, spelled as one. Anything else may have a `to_fs` of its own
/// (`Badge.new` in fixture ERB, which is never analyzed).
fn is_known_time(recv: &Expr) -> bool {
    match recv.ty.as_ref().map(Ty::peel_nilable) {
        Some(Ty::Time | Ty::Date) => true,
        None | Some(Ty::Untyped | Ty::Var { .. }) => is_date_receiver(recv) || is_plain_time_receiver(recv),
        Some(_) => false,
    }
}

/// A receiver typed as possibly nil. `nil.to_fs` raises, where
/// `nil.to_s` answers `""`.
fn may_be_nil(recv: &Expr) -> bool {
    recv.ty.as_ref().is_some_and(|t| !std::ptr::eq(t.peel_nilable(), t))
}

/// A read of a `typed_store` attribute declared `date`: `starts_on` or
/// `self.starts_on`.
fn is_store_date(recv: &Expr, formats: &TimeFormats) -> bool {
    matches!(&*recv.node, ExprNode::Send { recv: None, method, args, .. } if args.is_empty() && formats.store_dates.contains(method))
        || matches!(&*recv.node, ExprNode::Send { recv: Some(r), method, args, .. }
            if args.is_empty() && matches!(&*r.node, ExprNode::SelfRef) && formats.store_dates.contains(method))
}

/// A receiver that may hold a Date: one known as a Date, a `typed_store`
/// date attribute, or one whose type is not known.
fn may_be_date(recv: &Expr, formats: &TimeFormats) -> bool {
    is_date_receiver(recv)
        || is_store_date(recv, formats)
        || matches!(recv.ty.as_ref().map(Ty::peel_nilable), None | Some(Ty::Untyped | Ty::Var { .. }))
}

fn rewrite_to_fs(expr: &mut Expr, formats: &TimeFormats) {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else {
        return;
    };
    if !matches!(method.as_str(), "to_fs" | "to_formatted_s") {
        return;
    }
    // A bare `to_fs` is `to_fs(:default)`, as in Rails (#2709).
    let name = match args.as_slice() {
        [] => "default".to_string(),
        [format] => match format_name(format) {
            Some(name) => name,
            None => return decline(expr, "the format is not a literal"),
        },
        _ => return,
    };
    // Not a time's format: `Range#to_fs(:db)` writes a SQL BETWEEN, and has no runtime here.
    if matches!(recv.ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "Range") {
        return decline(expr, "a Range's formats are not lowered");
    }
    let recv = recv.clone();
    let span = expr.span;
    let bare = args.is_empty();
    // The bare form is read only on what is known to be a time: `self.to_fs`
    // in a class that defines its own `to_fs`, or a record's, stays its call.
    if bare && !is_known_time(&recv) {
        return;
    }
    // Without the app's tables, its own `:default` may be registered:
    // kept as written.
    if name == "default" && !formats.from_app {
        if !bare {
            decline(expr, "the app's formats are not in reach here");
        }
        return;
    }
    // A Date reads `Date::DATE_FORMATS`, which is not lowered: under a
    // name the app registers there, a call that may be on a Date is kept
    // as written rather than given the Time table's or `to_s`.
    if formats.date_names.contains(&Symbol::from(name.as_str())) && may_be_date(&recv, formats) {
        return decline(expr, "the app registers this format for a Date, and the Date table is not lowered");
    }
    // A `typed_store` attribute declared `date` is typed `Time`, so a bare
    // call on it could take the Time table's `:default`: kept as written.
    if args.is_empty() && is_store_date(&recv, formats) {
        return decline(expr, "a typed_store date attribute is typed as a Time");
    }

    // An app's registration wins over a built-in of the same name, as
    // it does in Rails — `register` merges into that very table. The
    // table is `Time::DATE_FORMATS`; a Date reads `Date::DATE_FORMATS`,
    // a registry of its own, so a Date receiver skips it.
    if let Some(format) = formats.time.get(&Symbol::from(name.as_str())).filter(|_| !is_date_receiver(&recv)) {
        match format {
            crate::app::TimeFormat::Strftime { format } => {
                *expr.node = strftime_call(recv, format, span);
            }
            crate::app::TimeFormat::Lambda { method } => {
                let Some(param) = method.params.first() else {
                    return decline(expr, "the app's format lambda takes no parameter");
                };
                // The receiver is substituted into the body once per
                // mention of the parameter, so a re-evaluated one would
                // be a behavior change, not just a slower one.
                if !crate::lower::case_lambda::is_pure_read(&recv) {
                    return decline(expr, "the receiver is not a pure read to substitute");
                }
                let mut body = method.body.clone();
                crate::lower::case_lambda::subst(&mut body, &param.name, &recv);
                // The lambda was not in the tree this walk already grounded.
                super::time_calendar::ground_crystal_time_bridge_tree(&mut body);
                // `to_fs` is `formatter.call(self).to_s` — the `.to_s` is
                // Rails', not ours, and it is what makes campfire's
                // Integer-returning `:epoch` agree with the Str the
                // analyzer types this call as.
                *expr.node = ExprNode::Send {
                    recv: Some(body),
                    method: Symbol::from("to_s"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                };
            }
        }
        return;
    }

    // `:default` with no registration of the app's: ActiveSupport answers `to_s` (#2709).
    // Not on what may be nil, where `to_s` would answer `""` and `to_fs`
    // raises: a bare call is kept as written, a `:default` declines below.
    if name == "default" && is_known_time(&recv) && !may_be_nil(&recv) {
        *expr.node = ExprNode::Send { recv: Some(recv), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false };
        return;
    }
    if bare {
        return;
    }
    // A Date has its own table (`Date::DATE_FORMATS`): `:db` is
    // `%Y-%m-%d`, and nothing is converted to UTC — a Date has no
    // `getutc`. A receiver is a Date when the analyzer typed it one, or
    // when it is spelled as one: fixture ERB is never analyzed, and
    // `<%= Date.today.to_fs(:db) %>` is its idiom for a date column.
    let builtin = if is_date_receiver(&recv) { builtin_date_format(&name) } else { builtin_time_format(&name) };
    match builtin {
        Some(Builtin::Strftime(fmt)) => *expr.node = strftime_call(recv, fmt, span),
        // Only a TimeWithZone converts (`utc.to_fs(format)`); a plain
        // Time formats in its own offset. Every time Rails hands an app
        // is zoned (`2.days.ago`, `Time.current`, an attribute), so only
        // a Time built from the `Time` class's own constructors is plain.
        Some(Builtin::UtcStrftime(fmt)) if is_plain_time_receiver(&recv) => *expr.node = strftime_call(recv, fmt, span),
        Some(Builtin::UtcStrftime(fmt)) => {
            // Typed as the `httpdate` grounding types its `getutc`.
            let getutc_ty = match recv.ty.as_ref() {
                None | Some(Ty::Var { .. }) => None,
                Some(Ty::Untyped) => Some(Ty::Untyped),
                Some(_) => Some(Ty::Time),
            };
            let mut getutc = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(recv),
                    method: Symbol::from("getutc"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            );
            getutc.ty = getutc_ty;
            *expr.node = strftime_call(getutc, fmt, span);
        }
        Some(Builtin::Method(m)) => {
            *expr.node = ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from(m),
                args: vec![],
                block: None,
                parenthesized: false,
            }
        }
        None => decline(expr, &format!("`{name}` is not a format we have measured")),
    }
}

/// The format name a `to_fs` argument spells, if it is a literal.
fn format_name(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
            Some(value.as_str().to_string())
        }
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.clone()),
        _ => None,
    }
}

fn decline(expr: &Expr, why: &str) {
    crate::emit::diagnostics::push(crate::lower::residue_diagnostic(
        "time_to_fs",
        "to_fs",
        expr.span,
        why,
        format!(
            "`to_fs` left in source shape ({why}) — no target implements it, \
             so this call will raise. Rails' own fallback is `to_s`, which is \
             deliberately NOT emitted here: it would render a readable date \
             where the app asked for a format, silently"
        ),
    ));
}
