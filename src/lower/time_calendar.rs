// Not reopened on `Time` / `Date` (no built-in reopening, and spinel cannot
// dispatch one): each extension grounds to a function in
// runtime/ruby/active_support_ext.rb (Time) or the date-gated
// runtime/spinel/active_support_date_parsing.rb (`date_*` family).
use crate::app::App;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

/// `Time.find_zone(name)` → `ActiveSupport::TimeZone.lookup(name)`, the
/// runtime port's zone-or-nil. Test bodies take this one rewrite too
/// (`fused::rewrite_test_node`): a test reads a zone as the app does.
pub(crate) fn rewrite_find_zone(expr: &mut Expr) -> bool {
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node {
        let time_class = matches!(&*r.node, ExprNode::Const { path }
            if path.last().is_some_and(|s| s.as_str() == "Time")
                && path.iter().rev().skip(1).all(|s| s.as_str().is_empty()));
        if time_class && method.as_str() == "find_zone" && args.len() == 1 {
            *r = Expr::new(r.span, ExprNode::Const {
                path: vec![Symbol::from("ActiveSupport"), Symbol::from("TimeZone")],
            });
            *method = Symbol::from("lookup");
            return true;
        }
    }
    false
}

/// `"…".to_date`, not where the app defines a `String#to_date` of its own.
pub(crate) fn rewrite_string_to_date(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else { return };
    if method.as_str() == "to_date" && args.is_empty() && may_be_string(r) {
        *expr.node = active_support_call("value_to_date", vec![r.clone()]);
        expr.ty = Some(Ty::Union { variants: vec![Ty::Date, Ty::Nil].into() });
    }
}

pub(crate) fn is_time_beside_date(left: &Expr, right: &Expr) -> bool {
    is_time_value(left) && is_date_value(right) || is_date_value(left) && is_time_value(right)
}

/// `time < date`: Rails compares the two as DateTimes, where a Date is midnight in UTC, whatever the zone. Ruby raises, and
/// answers false for `==`.
fn compare_with_date(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(left), method, args, block: None, .. } = &mut *expr.node else { return };
    if !matches!(method.as_str(), "<" | "<=" | ">" | ">=" | "==" | "!=" | "<=>") {
        return;
    }
    let [right] = &mut args[..] else { return };
    if !is_time_beside_date(left, right) {
        return;
    }
    for operand in [left, right] {
        let convert = if is_date_value(operand) { "date_in_utc" } else { "time_beside_date" };
        let ty = match &operand.ty {
            Some(Ty::Union { .. }) => Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() },
            _ => Ty::Time,
        };
        let given = std::mem::replace(operand, Expr::new(operand.span, ExprNode::Seq { exprs: Vec::new() }));
        *operand.node = active_support_call(convert, vec![given]);
        operand.ty = Some(ty);
    }
}

pub(crate) fn rewrite_node(expr: &mut Expr) {
    compare_with_date(expr);
    // Crystal prints these names literally. The rewrite used to live in
    // `emit/crystal/expr.rs`. `time_current` calls the same function on
    // the node it just built (`Time.current`, `to_fs(:iso8601)`).
    ground_crystal_time_bridge(expr);
    if rewrite_find_zone(expr) {
        return;
    }
    // Not `TimeZone[name]`: a class-side index is an operator on the strict targets; the runtime port answers it as `lookup`.
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node {
        if method.as_str() == "[]" && args.len() == 1 && is_time_zone_class(r) {
            *method = Symbol::from("lookup");
            return;
        }
        if method.as_str() == "formatted_offset" && args.is_empty() && matches!(r.ty, Some(Ty::Time)) {
            let time = r.clone();
            *expr.node = active_support_call("formatted_offset", vec![time]);
            expr.ty = Some(Ty::Str);
            return;
        }
    }
    if let ExprNode::Send { recv: Some(r), method, .. } = &mut *expr.node {
        if is_time_const(r) && method.as_str() == "use_zone" {
            *r = Expr::new(r.span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] });
            return;
        }
    }
    let ExprNode::Send {
        recv: Some(r),
        method,
        args,
        block: None,
        ..
    } = &*expr.node
    else {
        return;
    };
    // Not left to `Time.zone`: Spinel has none.
    if is_time_zone_send(r) && method.as_str() == "local" && (1..=6).contains(&args.len()) && args.iter().all(|a| a.ty == Some(Ty::Int)) {
        let rest = [1, 1, 0, 0, 0, 0].into_iter().skip(args.len() - 1);
        let rest = rest.map(|value| {
            let mut lit = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value } });
            lit.ty = Some(Ty::Int);
            lit
        });
        let parts = args.iter().cloned().chain(rest).collect();
        *expr.node = active_support_call("local_time", parts);
        expr.ty = Some(Ty::Time);
        return;
    }
    if is_time_zone_send(r) && args.is_empty() {
        let today = || date_expr(active_support_call("date_current", vec![now()]));
        let is_tzinfo = method.as_str() == "tzinfo";
        let is_date = matches!(method.as_str(), "today" | "yesterday" | "tomorrow");
        let grounded = match method.as_str() {
            "now" => active_support_call("now", vec![]),
            "today" => *today().node,
            "yesterday" => active_support_call("date_yesterday", vec![today()]),
            "tomorrow" => active_support_call("date_tomorrow", vec![today()]),
            "tzinfo" => active_support_call("current_tzinfo", vec![]),
            _ => return,
        };
        *expr.node = grounded;
        // `Time.zone.tzinfo` keeps the TimeZoneInfo type analysis gave it.
        if !is_tzinfo {
            expr.ty = Some(if is_date { Ty::Date } else { Ty::Time });
        }
        return;
    }
    if is_time_const(r)
        && let ("days_in_month", [month, rest @ ..]) = (method.as_str(), args.as_slice())
        && rest.len() <= 1
        && args.iter().all(|a| matches!(a.ty, Some(Ty::Int)))
        // The runtime takes the year first, so two calls would run in the other order.
        && (rest.is_empty() || args.iter().all(effect_free))
    {
        let year = rest.first().cloned().unwrap_or_else(|| {
            Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(now()), method: Symbol::from("year"), args: vec![], block: None, parenthesized: false })
        });
        *expr.node = active_support_call("days_in_month", vec![year, month.clone()]);
        expr.ty = Some(Ty::Int);
        return;
    }
    // Rails `Date.current` / `Date.yesterday` / `Date.tomorrow` — class-side.
    if is_date_const(r) && args.is_empty() {
        let grounded = match method.as_str() {
            "current" => active_support_call("date_current", vec![now()]),
            "yesterday" => {
                active_support_call("date_yesterday", vec![date_expr(active_support_call("date_current", vec![now()]))])
            }
            "tomorrow" => {
                active_support_call("date_tomorrow", vec![date_expr(active_support_call("date_current", vec![now()]))])
            }
            _ => return,
        };
        *expr.node = grounded;
        expr.ty = Some(Ty::Date);
        return;
    }
    // `Integer#in_time_zone` — epoch seconds (ActiveSupport Numeric).
    if is_int_value(r) && method.as_str() == "in_time_zone" && args.len() <= 1 {
        let epoch = time_expr(active_support_call("time_at_epoch", vec![r.clone()]));
        let grounded = match args.first() {
            Some(zone) => active_support_call("in_time_zone", vec![epoch, zone_name_arg(zone)]),
            None => active_support_call("present", vec![epoch]),
        };
        *expr.node = grounded;
        expr.ty = Some(Ty::Time);
        return;
    }
    if is_date_value(r) {
        let recv = r.clone();
        let method_name = method.as_str().to_string();
        let call_args = args.to_vec();
        rewrite_date_value(expr, &recv, &method_name, &call_args);
        return;
    }
    if !is_time_value(r) {
        return;
    }
    // Not a plain Time's: that one carries its own zone, which may not be the current one.
    let is_time = match &r.ty {
        Some(Ty::Class { id, .. }) => id.0.as_str() == "Time",
        ty => *ty == Some(Ty::Time),
    };
    if is_time && !is_root_time_const(r) && !super::time_current::is_plain_time_receiver(r) {
        let named = match (method.as_str(), args.as_slice()) {
            ("zone", []) => Some(("zone_abbreviation", Ty::Str)),
            ("dst?" | "isdst", []) => Some(("dst?", Ty::Bool)),
            ("strftime", [format]) if matches!(&*format.node, ExprNode::Lit { value: Literal::Str { value } } if value.contains("%Z") && !value.contains("%%")) => {
                Some(("strftime_named", Ty::Str))
            }
            _ => None,
        };
        if let Some((target, ty)) = named {
            *expr.node = active_support_call(target, std::iter::once(r.clone()).chain(args.iter().cloned()).collect());
            expr.ty = Some(ty);
            return;
        }
    }
    if method.as_str() == "change"
        && matches!(r.ty, Some(Ty::Time))
        && let Some(usec) = change_usec_arg(args)
    {
        *expr.node = active_support_call("change_time_usec", vec![r.clone(), usec]);
        expr.ty = Some(Ty::Time);
        return;
    }
    if method.as_str() == "change"
        && matches!(r.ty, Some(Ty::Time))
        && let Some(parts) = change_time_args(args)
    {
        *expr.node = active_support_call("change_time", std::iter::once(r.clone()).chain(parts).collect());
        expr.ty = Some(Ty::Time);
        return;
    }
    if method.as_str() == "to_date" && args.is_empty() {
        *expr.node = active_support_call("date_current", vec![r.clone()]);
        expr.ty = Some(Ty::Date);
        return;
    }
    if method.as_str() == "in_time_zone" && args.len() <= 1 {
        let grounded = match args.first() {
            Some(zone) => active_support_call("in_time_zone", vec![r.clone(), zone_name_arg(zone)]),
            None => active_support_call("present", vec![r.clone()]),
        };
        *expr.node = grounded;
        return;
    }
    if let (Some(unit), true) = (all_range_unit(method.as_str()), args.is_empty()) {
        let edge = |side: &str| time_expr(active_support_call(&format!("{side}_of_{unit}"), vec![r.clone()]));
        *expr.node = ExprNode::Range { begin: Some(edge("beginning")), end: Some(edge("end")), exclusive: false };
        return;
    }
    let weekday = match method.as_str() {
        "sunday?" => Some(0),
        "monday?" => Some(1),
        "tuesday?" => Some(2),
        "wednesday?" => Some(3),
        "thursday?" => Some(4),
        "friday?" => Some(5),
        "saturday?" => Some(6),
        _ => None,
    };
    if let (Some(n), true) = (weekday, args.is_empty()) {
        let lit = Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: Literal::Int { value: n },
            },
        );
        *expr.node = active_support_call("on_wday?", vec![r.clone(), lit]);
        return;
    }
    if let Some(parts) = (method.as_str() == "advance").then(|| advance_args(args, true)).flatten() {
        *expr.node = active_support_call("advance_time", std::iter::once(r.clone()).chain(parts).collect());
        expr.ty = Some(Ty::Time);
        return;
    }
    // Not left to Ruby: `Time` has no `since`, and Rails' is `self + seconds`.
    if matches!(method.as_str(), "since" | "in" | "ago")
        && let [seconds] = args.as_slice()
        && matches!(seconds.ty, Some(Ty::Int | Ty::Float))
    {
        let op = Symbol::from(if method.as_str() == "ago" { "-" } else { "+" });
        *expr.node = ExprNode::Send { recv: Some(r.clone()), method: op, args: args.clone(), block: None, parenthesized: false };
        expr.ty = Some(Ty::Time);
        return;
    }
    if let Some((target, wday)) = occurring(method.as_str(), args) {
        *expr.node = active_support_call(target, vec![r.clone(), wday]);
        expr.ty = Some(Ty::Time);
        return;
    }
    let (target, max_args) = match method.as_str() {
        "beginning_of_quarter" | "at_beginning_of_quarter" => ("beginning_of_quarter", 0),
        "end_of_quarter" | "at_end_of_quarter" => ("end_of_quarter", 0),
        "next_quarter" => ("next_quarter", 0),
        "prev_quarter" | "last_quarter" => ("prev_quarter", 0),
        "quarter" => ("quarter", 0),
        "monday" => ("beginning_of_week", 0),
        "sunday" => ("end_of_week", 0),
        "next_weekday" => ("next_weekday", 0),
        "prev_weekday" | "last_weekday" => ("prev_weekday", 0),
        "seconds_since_midnight" => ("seconds_since_midnight", 0),
        "seconds_until_end_of_day" => ("seconds_until_end_of_day", 0),
        "beginning_of_minute" | "at_beginning_of_minute" => ("beginning_of_minute", 0),
        "end_of_minute" | "at_end_of_minute" => ("end_of_minute", 0),
        "beginning_of_hour" | "at_beginning_of_hour" => ("beginning_of_hour", 0),
        "end_of_hour" | "at_end_of_hour" => ("end_of_hour", 0),
        "beginning_of_day" | "at_beginning_of_day" | "midnight" | "at_midnight" => {
            ("beginning_of_day", 0)
        }
        "end_of_day" | "at_end_of_day" => ("end_of_day", 0),
        "noon" | "at_noon" | "middle_of_day" | "at_middle_of_day" => ("noon", 0),
        "beginning_of_week" | "at_beginning_of_week" => ("beginning_of_week", 1),
        "end_of_week" | "at_end_of_week" => ("end_of_week", 1),
        "beginning_of_month" | "at_beginning_of_month" => ("beginning_of_month", 0),
        "end_of_month" | "at_end_of_month" => ("end_of_month", 0),
        "beginning_of_year" | "at_beginning_of_year" => ("beginning_of_year", 0),
        "end_of_year" | "at_end_of_year" => ("end_of_year", 0),
        "next_week" => ("next_week", 0),
        "prev_week" | "last_week" => ("prev_week", 0),
        "yesterday" => ("yesterday", 0),
        "tomorrow" => ("tomorrow", 0),
        "days_since" | "next_day" => ("days_since", 1),
        "days_ago" | "prev_day" => ("days_ago", 1),
        "weeks_since" => ("weeks_since", 1),
        "weeks_ago" => ("weeks_ago", 1),
        "months_since" | "next_month" => ("months_since", 1),
        "months_ago" | "prev_month" => ("months_ago", 1),
        "last_month" => ("months_ago", 0),
        "years_since" | "next_year" => ("years_since", 1),
        "years_ago" | "prev_year" => ("years_ago", 1),
        "last_year" => ("years_ago", 0),
        "today?" => ("today?", 0),
        "yesterday?" => ("yesterday?", 0),
        "tomorrow?" => ("tomorrow?", 0),
        "past?" => ("past?", 0),
        "future?" => ("future?", 0),
        "on_weekend?" => ("on_weekend?", 0),
        "on_weekday?" => ("on_weekday?", 0),
        _ => return,
    };
    if args.len() > max_args {
        return;
    }
    let Some(args) = calendar_args(target, args) else { return };
    let mut call_args = vec![r.clone()];
    call_args.extend(args);
    if matches!(
        target,
        "today?" | "yesterday?" | "tomorrow?" | "past?" | "future?"
    ) {
        call_args.push(now());
    }
    *expr.node = active_support_call(target, call_args);
}

pub(crate) fn date_calendar_duration(expr: &Expr) -> Option<(&'static str, &Expr)> {
    let ExprNode::Send { recv: Some(count), method, args, block: None, .. } = &*expr.node else { return None };
    if !args.is_empty() || !matches!(count.ty, Some(Ty::Int)) {
        return None;
    }
    let unit = match method.as_str() {
        "day" | "days" => "days",
        "week" | "weeks" => "weeks",
        "month" | "months" => "months",
        "year" | "years" => "years",
        _ => return None,
    };
    Some((unit, count))
}

fn rewrite_date_value(expr: &mut Expr, r: &Expr, method: &str, args: &[Expr]) {
    if matches!(method, "+" | "-") && args.len() == 1
        && let Some((unit, count)) = date_calendar_duration(&args[0])
    {
        let direction = if method == "+" { "since" } else { "ago" };
        *expr.node = active_support_call(&format!("date_{unit}_{direction}"), vec![r.clone(), count.clone()]);
        expr.ty = Some(Ty::Date);
        return;
    }
    if method == "in_time_zone" && args.len() <= 1 {
        let midnight = time_expr(active_support_call("date_at_midnight", vec![r.clone()]));
        let grounded = match args.first() {
            Some(zone) => active_support_call("in_time_zone", vec![midnight, zone_name_arg(zone)]),
            None => active_support_call("present", vec![midnight]),
        };
        *expr.node = grounded;
        expr.ty = Some(Ty::Time);
        return;
    }
    // Date → Time day edges: convert at midnight, then reuse Time helpers.
    if matches!(
        method,
        "beginning_of_day"
            | "at_beginning_of_day"
            | "midnight"
            | "at_midnight"
            | "end_of_day"
            | "at_end_of_day"
            | "noon"
            | "at_noon"
            | "middle_of_day"
            | "at_middle_of_day"
    ) && args.is_empty()
    {
        let midnight = time_expr(active_support_call("date_at_midnight", vec![r.clone()]));
        let target = match method {
            "end_of_day" | "at_end_of_day" => "end_of_day",
            "noon" | "at_noon" | "middle_of_day" | "at_middle_of_day" => "noon",
            _ => "beginning_of_day",
        };
        *expr.node = active_support_call(target, vec![midnight]);
        expr.ty = Some(Ty::Time);
        return;
    }
    if let (Some(unit), true) = (all_range_unit(method), args.is_empty()) {
        if unit == "day" {
            let midnight = time_expr(active_support_call("date_at_midnight", vec![r.clone()]));
            let edge = |side: &str| {
                time_expr(active_support_call(&format!("{side}_of_day"), vec![midnight.clone()]))
            };
            *expr.node = ExprNode::Range {
                begin: Some(edge("beginning")),
                end: Some(edge("end")),
                exclusive: false,
            };
            return;
        }
        let edge = |side: &str| {
            date_expr(active_support_call(&format!("date_{side}_of_{unit}"), vec![r.clone()]))
        };
        *expr.node = ExprNode::Range {
            begin: Some(edge("beginning")),
            end: Some(edge("end")),
            exclusive: false,
        };
        return;
    }
    let weekday = match method {
        "sunday?" => Some(0),
        "monday?" => Some(1),
        "tuesday?" => Some(2),
        "wednesday?" => Some(3),
        "thursday?" => Some(4),
        "friday?" => Some(5),
        "saturday?" => Some(6),
        _ => None,
    };
    if let (Some(n), true) = (weekday, args.is_empty()) {
        let lit = Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: Literal::Int { value: n },
            },
        );
        let midnight = time_expr(active_support_call("date_at_midnight", vec![r.clone()]));
        *expr.node = active_support_call("on_wday?", vec![midnight, lit]);
        return;
    }
    // Predicates compare calendar days against Date.current (Rails),
    // not midnight-Time vs wall clock (that makes "today" past? after noon).
    if matches!(method, "today?" | "yesterday?" | "tomorrow?" | "past?" | "future?")
        && args.is_empty()
    {
        let current = date_expr(active_support_call("date_current", vec![now()]));
        let target = match method {
            "today?" => "date_today?",
            "yesterday?" => "date_yesterday?",
            "tomorrow?" => "date_tomorrow?",
            "past?" => "date_past?",
            "future?" => "date_future?",
            _ => unreachable!(),
        };
        *expr.node = active_support_call(target, vec![r.clone(), current]);
        return;
    }
    if matches!(method, "on_weekend?" | "on_weekday?") && args.is_empty() {
        let midnight = time_expr(active_support_call("date_at_midnight", vec![r.clone()]));
        *expr.node = active_support_call(method, vec![midnight]);
        return;
    }
    // `Date + n` / `Date - n` — Spinel Date has no arithmetic; ground to day shifts.
    // Leave `Date - Date` alone (Rational day count; not modeled).
    if matches!(method, "+" | "-")
        && args.len() == 1
        && args[0]
            .ty
            .as_ref()
            .is_none_or(|t| matches!(t, Ty::Int | Ty::Var { .. }))
    {
        let target = if method == "+" {
            "date_days_since"
        } else {
            "date_days_ago"
        };
        *expr.node = active_support_call(target, vec![r.clone(), args[0].clone()]);
        expr.ty = Some(Ty::Date);
        return;
    }
    if let Some(parts) = (method == "advance").then(|| advance_args(args, false)).flatten() {
        *expr.node = active_support_call("date_advance", std::iter::once(r.clone()).chain(parts).collect());
        expr.ty = Some(Ty::Date);
        return;
    }
    if let Some(parts) = (method == "change").then(|| option_slots(args, &DATE_PARTS)).flatten() {
        *expr.node = active_support_call("date_change", std::iter::once(r.clone()).chain(parts).collect());
        expr.ty = Some(Ty::Date);
        return;
    }
    if let Some((target, wday)) = occurring(method, args) {
        *expr.node = active_support_call(&format!("date_{target}"), vec![r.clone(), wday]);
        expr.ty = Some(Ty::Date);
        return;
    }
    if method == "quarter" && args.is_empty() {
        let midnight = time_expr(active_support_call("date_at_midnight", vec![r.clone()]));
        *expr.node = active_support_call("quarter", vec![midnight]);
        expr.ty = Some(Ty::Int);
        return;
    }
    let (target, max_args) = match method {
        "beginning_of_quarter" | "at_beginning_of_quarter" => ("date_beginning_of_quarter", 0),
        "end_of_quarter" | "at_end_of_quarter" => ("date_end_of_quarter", 0),
        "next_quarter" => ("date_next_quarter", 0),
        "prev_quarter" | "last_quarter" => ("date_prev_quarter", 0),
        "monday" => ("date_beginning_of_week", 0),
        "sunday" => ("date_end_of_week", 0),
        "next_weekday" => ("date_next_weekday", 0),
        "prev_weekday" | "last_weekday" => ("date_prev_weekday", 0),
        "beginning_of_week" | "at_beginning_of_week" => ("date_beginning_of_week", 1),
        "end_of_week" | "at_end_of_week" => ("date_end_of_week", 1),
        "beginning_of_month" | "at_beginning_of_month" => ("date_beginning_of_month", 0),
        "end_of_month" | "at_end_of_month" => ("date_end_of_month", 0),
        "beginning_of_year" | "at_beginning_of_year" => ("date_beginning_of_year", 0),
        "end_of_year" | "at_end_of_year" => ("date_end_of_year", 0),
        "next_week" => ("date_next_week", 0),
        "prev_week" | "last_week" => ("date_prev_week", 0),
        "yesterday" => ("date_yesterday", 0),
        "tomorrow" => ("date_tomorrow", 0),
        "days_since" | "next_day" => ("date_days_since", 1),
        "days_ago" | "prev_day" => ("date_days_ago", 1),
        "weeks_since" => ("date_weeks_since", 1),
        "weeks_ago" => ("date_weeks_ago", 1),
        "months_since" | "next_month" => ("date_months_since", 1),
        "months_ago" | "prev_month" => ("date_months_ago", 1),
        "last_month" => ("date_months_ago", 0),
        "years_since" | "next_year" => ("date_years_since", 1),
        "years_ago" | "prev_year" => ("date_years_ago", 1),
        "last_year" => ("date_years_ago", 0),
        _ => return,
    };
    if args.len() > max_args {
        return;
    }
    let Some(args) = calendar_args(target, args) else { return };
    let mut call_args = vec![r.clone()];
    call_args.extend(args);
    *expr.node = active_support_call(target, call_args);
    expr.ty = Some(Ty::Date);
}

pub(crate) fn week_start_wday(arg: &Expr) -> Option<i64> {
    // Not `Date.beginning_of_week` (the configured default): only a literal names a day the lowering can fix.
    let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node else { return None };
    ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"]
        .iter()
        .position(|day| *day == value.as_str())
        .map(|wday| wday as i64)
}

fn calendar_args(target: &str, args: &[Expr]) -> Option<Vec<Expr>> {
    if !target.ends_with("_of_week") {
        return Some(args.to_vec());
    }
    args.iter()
        .map(|arg| {
            week_start_wday(arg).map(|wday| {
                let mut lit = Expr::new(arg.span, ExprNode::Lit { value: Literal::Int { value: wday } });
                lit.ty = Some(Ty::Int);
                lit
            })
        })
        .collect()
}

// Not a runtime Range: spinel's Range holds Integer endpoints only, so `where` has to meet the literal and render it as SQL.
fn all_range_unit(method: &str) -> Option<&'static str> {
    match method {
        "all_day" => Some("day"),
        "all_week" => Some("week"),
        "all_month" => Some("month"),
        "all_quarter" => Some("quarter"),
        "all_year" => Some("year"),
        _ => None,
    }
}

// Not a zone object passed through: `ActiveSupport.in_time_zone` keeps one parameter type, `String?`, so Spinel needs no union for it.
fn zone_name_arg(zone: &Expr) -> Expr {
    let is_zone = |t: &Ty| matches!(t, Ty::Class { id, .. } if id.0.as_str() == "ActiveSupport::TimeZone");
    let zone_object = match &zone.ty {
        Some(Ty::Union { variants }) => {
            variants.iter().any(is_zone) && variants.iter().all(|v| is_zone(v) || matches!(v, Ty::Nil))
        }
        Some(t) => is_zone(t),
        None => false,
    };
    if !zone_object {
        return zone.clone();
    }
    let mut name = Expr::new(Span::synthetic(), active_support_call("zone_name", vec![zone.clone()]));
    name.ty = Some(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
    name
}

fn time_expr(node: ExprNode) -> Expr {
    let mut e = Expr::new(Span::synthetic(), node);
    e.ty = Some(Ty::Time);
    e
}

fn date_expr(node: ExprNode) -> Expr {
    let mut e = Expr::new(Span::synthetic(), node);
    e.ty = Some(Ty::Date);
    e
}

fn now() -> Expr {
    time_expr(active_support_call("now", vec![]))
}

fn is_time_zone_class(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Const { path }
        if matches!(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(),
            ["ActiveSupport", "TimeZone"] | ["", "ActiveSupport", "TimeZone"]))
}

fn change_usec_arg(args: &[Expr]) -> Option<Expr> {
    let [options] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*options.node else { return None };
    let [(key, value)] = entries.as_slice() else { return None };
    if matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "usec")
        && matches!(value.ty, Some(Ty::Int))
    {
        Some(value.clone())
    } else {
        None
    }
}

/// `change(...)`'s options as `ActiveSupport.change_time`'s positional
/// arguments (year, month, day, hour, min, sec, usec, nsec), nil for an
/// option not given. Only a literal options Hash of those keys with
/// Integer values: `:offset` / `:zone` and a computed Hash keep the call.
fn change_time_args(args: &[Expr]) -> Option<Vec<Expr>> {
    option_slots(args, &["year", "month", "day", "hour", "min", "sec", "usec", "nsec"])
}

const DATE_PARTS: [&str; 3] = ["year", "month", "day"];

/// `advance`'s options in the runtime's order. A Date takes the date units only: Rails' `Date#advance` drops the others.
fn advance_args(args: &[Expr], time: bool) -> Option<Vec<Expr>> {
    let units = ["years", "months", "weeks", "days", "hours", "minutes", "seconds"];
    option_slots(args, if time { &units } else { &units[..4] })
}

/// Whether the lowering answers this call on a Date, so the analyzer types no other.
pub(crate) fn date_options_answered(method: &str, args: &[Expr]) -> bool {
    match method {
        "advance" => advance_args(args, false).is_some(),
        "change" => option_slots(args, &DATE_PARTS).is_some(),
        _ => occurring(method, args).is_some(),
    }
}

/// `next_occurring(:monday)`: the runtime function and the day's number.
fn occurring(method: &str, args: &[Expr]) -> Option<(&'static str, Expr)> {
    let target = match method {
        "next_occurring" => "next_occurring",
        "prev_occurring" => "prev_occurring",
        _ => return None,
    };
    let [day] = args else { return None };
    let mut wday = Expr::new(day.span, ExprNode::Lit { value: Literal::Int { value: week_start_wday(day)? } });
    wday.ty = Some(Ty::Int);
    Some((target, wday))
}

fn effect_free(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. })
}

fn option_slots(args: &[Expr], keys: &[&str]) -> Option<Vec<Expr>> {
    let [options] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*options.node else { return None };
    if entries.is_empty() {
        return None;
    }
    let mut out: Vec<Option<Expr>> = vec![None; keys.len()];
    // The positional call evaluates the values in slot order. When that is
    // not the order written, only values whose reading has no effect may
    // move (`change(sec: shift, min: shift)` must shift for `sec` first).
    let mut in_order = true;
    let mut last_slot = 0;
    for (key, value) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: name } } = &*key.node else { return None };
        let slot = keys.iter().position(|k| *k == name.as_str())?;
        if !matches!(value.ty, Some(Ty::Int)) || out[slot].is_some() {
            return None;
        }
        in_order &= slot >= last_slot;
        last_slot = slot;
        out[slot] = Some(value.clone());
    }
    if !in_order && !entries.iter().all(|(_, value)| effect_free(value)) {
        return None;
    }
    Some(
        out.into_iter()
            .map(|v| {
                v.unwrap_or_else(|| {
                    let mut nil = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
                    nil.ty = Some(Ty::Nil);
                    nil
                })
            })
            .collect(),
    )
}

pub(super) fn active_support_call(method: &str, args: Vec<Expr>) -> ExprNode {
    let mut recv = Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: vec![Symbol::from("ActiveSupport")],
        },
    );
    recv.ty = Some(Ty::Class {
        id: ClassId(Symbol::from("ActiveSupport")),
        args: vec![].into(),
    });
    ExprNode::Send {
        recv: Some(recv),
        method: Symbol::from(method),
        parenthesized: !args.is_empty(),
        args,
        block: None,
    }
}

/// `Time.now.utc` (zero args, bare or root `Time`) → `Time.utc`.
/// Zero-arg `iso8601` on a time value, or on that clock, → `to_rfc3339`.
///
/// `Foo::Time` is a different constant: `Foo::Time.now.utc` stays a chain.
/// An unknown receiver, a `Date`, and an application class keep `iso8601`
/// — those targets print the method name, and only `Time` grew
/// `to_rfc3339`. `Time.utc(year, …)` and `iso8601(n)` stay: Crystal's
/// clock is the no-arg class method, and an explicit fraction is a
/// different call.
pub(crate) fn ground_crystal_time_bridge(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node else {
        return;
    };
    if method.as_str() == "iso8601" && args.is_empty() && is_time_rfc3339_receiver(r) {
        *method = Symbol::from("to_rfc3339");
        expr.decisions |= crate::expr::GROUNDED_TIME_FORMAT;
        return;
    }
    if method.as_str() != "utc" || !args.is_empty() {
        return;
    }
    // The send is already `.utc`. Point it at `Time` instead of rebuilding
    // the node, so `parenthesized` and the surrounding expr stay.
    let Some(time) = time_now_const(r) else { return };
    *r = time;
}

/// A tree spliced in after the postorder walk (`to_fs` format lambdas).
pub(crate) fn ground_crystal_time_bridge_tree(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut ground_crystal_time_bridge_tree);
    ground_crystal_time_bridge(expr);
}

/// The `Time` constant under `Time.now`, cloned so the clock send can
/// reuse it as `Time.utc`.
fn time_now_const(now_send: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: Some(inner), method, args, block: None, .. } = &*now_send.node else {
        return None;
    };
    if method.as_str() != "now" || !args.is_empty() {
        return None;
    }
    if is_root_time_const(inner) { Some(inner.clone()) } else { None }
}

/// Bare `Time` and rooted `::Time`. A namespaced `Foo::Time` is not the
/// stdlib clock — same rule as the TypeScript emitter.
fn is_root_time_const(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Const { path }
        if path.last().is_some_and(|s| s.as_str() == "Time")
            && path.iter().rev().skip(1).all(|s| s.as_str().is_empty()))
}

/// `Time.now` / `Time.utc` / `Time.now.utc`, including the rooted form.
/// The type stamp is missing on some synthesized chains; the shape is
/// still the stdlib clock.
fn is_stdlib_time_clock(e: &Expr) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if !args.is_empty() {
        return false;
    }
    match method.as_str() {
        "now" | "utc" if is_root_time_const(r) => true,
        "utc" => is_stdlib_time_clock(r),
        _ => false,
    }
}

/// A zero-arg `to_rfc3339` on this receiver is the grounded time format.
/// Emitters use the same test so an application method of that name
/// keeps normal dispatch.
pub(crate) fn is_time_rfc3339_receiver(recv: &Expr) -> bool {
    if is_root_time_const(recv) {
        return false;
    }
    is_time_value(recv) || is_stdlib_time_clock(recv)
}

fn is_time_const(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Time")
}

fn is_date_const(e: &Expr) -> bool {
    // Bare `Date` and rooted `::Date` (empty leading path segments) are the
    // top-level constant — see #517.
    matches!(&*e.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Date")
        && path.iter().rev().skip(1).all(|s| s.as_str().is_empty()))
}

/// Every `tz.tzinfo`, `Time.zone.tzinfo` and zone lookup by name
/// (`Time.find_zone(…)`, `ActiveSupport::TimeZone[…]`) the app makes, in its views,
/// controllers, models and library classes. `ActiveSupport::TimeZone`
/// and `TimeZoneInfo` are ruby-family runtime classes, so
/// `project::report_tzinfo_reads` refuses these on the other targets.
pub(crate) fn tzinfo_reads(app: &App) -> Vec<Span> {
    fn visit(e: &Expr, out: &mut Vec<Span>) {
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node
            && !e.span.is_synthetic()
            && ((method.as_str() == "tzinfo"
                && (is_time_zone_send(r)
                    // A lookup's zone-or-nil too (`Time.find_zone(…)`).
                    || matches!(r.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveSupport::TimeZone")))
                // `Time.zone.tzinfo` as this pass grounds it, which keeps the call's span.
                // A zone looked up by name (`Time.find_zone(…)`, `TimeZone[…]`, as this pass grounds them).
                || (matches!(method.as_str(), "lookup" | "find_zone" | "[]")
                    && args.len() == 1
                    && (is_time_zone_class(r) || (method.as_str() == "find_zone" && is_root_time_const(r))))
                || (method.as_str() == "current_tzinfo"
                    && args.is_empty()
                    && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveSupport")))
        {
            out.push(e.span);
        }
        e.node.for_each_child(&mut |c| visit(c, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(&view.body, &mut out);
    }
    for controller in &app.controllers {
        for item in &controller.body {
            if let crate::dialect::ControllerBodyItem::Action { action, .. } = item {
                visit(&action.body, &mut out);
            }
        }
    }
    // Association scopes too (`has_many :x, -> { … }`), which the hook
    // walk leaves out.
    super::for_each_emit_body_ref(app, &mut |body| visit(body, &mut out));
    out.sort_by_key(|s| (s.file.0, s.start));
    out.dedup();
    out
}

fn is_time_zone_send(e: &Expr) -> bool {
    matches!(&*e.node,
        ExprNode::Send { recv: Some(z), method, args, block: None, .. }
            if method.as_str() == "zone" && args.is_empty() && is_root_time_const(z))
}

// Not every `Time`-typed receiver: the `Time` constant and `Time.zone` flatten onto the same type as a Time value.
/// A String or a request parameter, or one of those beside the shapes `ActiveSupport.value_to_date` answers or refuses.
fn may_be_string(e: &Expr) -> bool {
    let param = |t: &Ty| matches!(t, Ty::Class { id, .. } if matches!(id.0.as_str(), "ActionController::Parameters" | crate::analyze::PARAM_VALUE));
    let known = |t: &Ty| {
        param(t)
            || matches!(t, Ty::Str | Ty::Nil | Ty::Date | Ty::Time | Ty::Int | Ty::Float | Ty::Bool | Ty::Array { .. } | Ty::Hash { .. })
            || matches!(t, Ty::Class { id, .. } if id.0.as_str() == "ActionDispatch::Http::UploadedFile")
    };
    match &e.ty {
        Some(Ty::Str) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| *v == Ty::Str || param(v)) && variants.iter().all(known),
        Some(ty) => param(ty),
        None => false,
    }
}

pub(crate) fn is_time_value(e: &Expr) -> bool {
    if is_time_const(e) || is_time_zone_send(e) {
        return false;
    }
    let is_time = |t: &Ty| {
        matches!(t, Ty::Time) || matches!(t, Ty::Class { id, .. } if id.0.as_str() == "Time")
    };
    match &e.ty {
        Some(Ty::Union { variants }) => {
            variants.iter().any(is_time)
                && variants.iter().all(|v| is_time(v) || matches!(v, Ty::Nil))
        }
        Some(t) => is_time(t),
        None => false,
    }
}

pub(crate) fn is_date_value(e: &Expr) -> bool {
    if is_date_const(e) {
        return false;
    }
    let is_date = |t: &Ty| {
        matches!(t, Ty::Date) || matches!(t, Ty::Class { id, .. } if id.0.as_str() == "Date")
    };
    match &e.ty {
        Some(Ty::Union { variants }) => {
            variants.iter().any(is_date)
                && variants.iter().all(|v| is_date(v) || matches!(v, Ty::Nil))
        }
        Some(t) => is_date(t),
        None => false,
    }
}

fn is_int_value(e: &Expr) -> bool {
    let is_int = |t: &Ty| matches!(t, Ty::Int);
    match &e.ty {
        Some(Ty::Union { variants }) => {
            variants.iter().any(is_int)
                && variants.iter().all(|v| is_int(v) || matches!(v, Ty::Nil))
        }
        Some(t) => is_int(t),
        None => false,
    }
}

/// A method `ActiveSupport::TimeZone` answers and nil does not: a call
/// of one on a lookup by name dispatches on the zone, or raises
/// NoMethodError on nil. `to_s` is nil's too, so it reads the lookup as
/// the zone-or-nil it is.
pub(crate) fn zone_only_method(method: &str) -> bool {
    matches!(method, "name" | "utc_offset" | "formatted_offset" | "now" | "iso8601" | "tzinfo")
}

/// `Time.find_zone("<name>")` (or the `TimeZone.lookup` this pass
/// grounds it to) with a String literal that Rails' MAPPING names, or the
/// IANA identifier it maps one to. Only such a lookup that is called on
/// directly with a `zone_only_method` is typed as a zone: elsewhere it
/// stays the zone-or-nil it is in Rails, which answers nil where the
/// host has no zone file for the name.
pub(crate) fn literal_zone_lookup(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
        if ((method.as_str() == "find_zone" && is_root_time_const(r))
            || (method.as_str() == "lookup" && is_time_zone_class(r)))
            && matches!(args.as_slice(), [name] if matches!(&*name.node,
                ExprNode::Lit { value: Literal::Str { value } } if rails_zone_name(value))))
}

/// A name Rails' `ActiveSupport::TimeZone::MAPPING` lists, or the IANA
/// identifier it maps one to. Read from the runtime's own table
/// (`ZONE_NAMES` in runtime/ruby/active_support_ext.rb), so the two
/// cannot drift.
pub(crate) fn rails_zone_name(name: &str) -> bool {
    static NAMES: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    NAMES
        .get_or_init(|| {
            let src = include_str!("../../runtime/ruby/active_support_ext.rb");
            let start = src.find("ZONE_NAMES = {").expect("ZONE_NAMES table");
            let end = start + src[start..].find("}.freeze").expect("end of ZONE_NAMES");
            src[start..end]
                .lines()
                .filter_map(|line| line.trim().strip_suffix(',').unwrap_or(line.trim()).split_once(" => "))
                .flat_map(|(k, v)| [k, v])
                .map(|q| q.trim().trim_matches('"').to_string())
                .collect()
        })
        .contains(name)
}
