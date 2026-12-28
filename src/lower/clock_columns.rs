//! Not a datetime's codec for a `t.time` column: Rails keeps the time of day alone, on 2000-01-01.

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::FixtureValue;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::schema::ColumnType;
use crate::span::Span;
use crate::ty::Ty;

/// Not one way: one `App` may be lowered for several targets.
pub fn mark(app: &mut App, ruby_family: bool) {
    for column in app.schema.tables.values_mut().flat_map(|table| &mut table.columns) {
        if !ruby_family {
            // Not kept: only the ruby family's runtime checks a value's width.
            column.integer_limit = None;
        }
        match column.col_type {
            ColumnType::Time if ruby_family && !column.array => column.col_type = ColumnType::Clock,
            ColumnType::Clock if !ruby_family => column.col_type = ColumnType::Time,
            _ => {}
        }
    }
}

pub fn has_clock_column(app: &App) -> bool {
    app.schema.tables.values().any(|table| table.columns.iter().any(|c| c.col_type == ColumnType::Clock))
}

/// Not a guess at any other form, which only a runtime can read.
pub fn stored_text(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let number = |text: &str, digits: std::ops::RangeInclusive<usize>| {
        (digits.contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse::<u32>().ok()).flatten()
    };
    let clock = match raw.split_once([' ', 'T']) {
        Some((day, clock)) => {
            let mut parts = day.split('-');
            number(parts.next()?, 4..=4)?;
            number(parts.next()?, 2..=2)?;
            number(parts.next()?, 2..=2)?;
            parts.next().is_none().then_some(clock)?
        }
        None => raw,
    };
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let mut parts = clock.split(':');
    let hour = number(parts.next()?, 1..=2).filter(|h| *h < 24)?;
    let min = number(parts.next()?, 2..=2).filter(|m| *m < 60)?;
    let sec = match parts.next() {
        Some(sec) => number(sec, 2..=2).filter(|s| *s < 60)?,
        None if fraction.is_empty() => 0,
        None => return None,
    };
    if parts.next().is_some() || (raw.ends_with('.') || !fraction.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let micros: String = fraction.chars().chain("000000".chars()).take(6).collect();
    Some(format!("2000-01-01 {hour:02}:{min:02}:{sec:02}.{micros}"))
}

/// Not the attribute's cast: Rails serializes a fixture's value without `Time.zone`.
pub(crate) fn fixture_text(value: Expr) -> Expr {
    let support = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] });
    let text = ExprNode::Send { recv: Some(support), method: Symbol::from("clock_query_text"), args: vec![value], block: None, parenthesized: true };
    super::typing::with_ty(Expr::new(Span::synthetic(), text), Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() })
}

pub(crate) fn is_fixture_text(value: &Expr) -> bool {
    matches!(&*value.node, ExprNode::Send { recv: Some(r), method, .. }
        if method.as_str() == "clock_query_text" && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveSupport"))
}

/// Not left silent: a target without the runtime would keep the value's own day, and show it in UTC in any zone.
pub fn refusals(app: &App, target: &str) -> Vec<Diagnostic> {
    let mut columns: Vec<(&ClassId, Vec<&Symbol>)> = app
        .models
        .iter()
        .filter_map(|m| {
            let table = app.schema.tables.get(&m.table.0)?;
            let times: Vec<&Symbol> = table.columns.iter().filter(|c| c.col_type == ColumnType::Time && !c.array).map(|c| &c.name).collect();
            (!times.is_empty()).then_some((&m.name, times))
        })
        .collect();
    if columns.is_empty() {
        return Vec::new();
    }
    // Not the models alone: an STI subclass is a library class, on its parent's table.
    let parents = app.class_parents();
    for lc in &app.library_classes {
        let times = crate::app::class_ancestors(&parents, lc.name.0.as_str())
            .find_map(|up| columns.iter().find(|(name, _)| name.0.as_str() == up).map(|(_, times)| times.clone()));
        if let Some(times) = times {
            columns.push((&lc.name, times));
        }
    }
    let mut walk = Walk { columns, zoned: crate::emit::ruby::app_presents_time_zoned(app), target, out: Vec::new() };
    super::for_each_owned_hook_body_ref(app, &mut |owner, body| walk.visit(body, owner));
    super::for_each_non_forwarding_body_ref(app, &mut |body| walk.visit(body, None));
    for view in &app.views {
        walk.visit(&view.body, None);
    }
    for test in &app.test_modules {
        for body in test.setup.iter().chain(test.tests.iter().map(|t| &t.body)).chain(test.helpers.iter().map(|h| &h.body)) {
            walk.visit(body, None);
        }
    }
    for fixture in &app.fixtures {
        let Some(times) = walk.of_class(&fixture.class_id()) else { continue };
        for (label, record) in &fixture.records {
            for (name, value) in record.iter().filter(|(name, _)| times.contains(name)) {
                let written = match value {
                    FixtureValue::Scalar(raw) => raw.trim().is_empty() || stored_text(raw).is_some(),
                    FixtureValue::Ruby(_) => false,
                };
                if !written {
                    let detail = format!("fixture `{}` of {} writes `{name}` in a form other than `HH:MM:SS`", label.as_str(), fixture.name.as_str());
                    walk.out.push(Diagnostic::unsupported(Span::synthetic(), Some(Symbol::from(target)), "time column", detail));
                }
            }
        }
    }
    let mut seen = crate::det::HashSet::default();
    walk.out.retain(|d| d.span.is_synthetic() || seen.insert(d.span));
    walk.out
}

struct Walk<'a> {
    columns: Vec<(&'a ClassId, Vec<&'a Symbol>)>,
    zoned: bool,
    target: &'a str,
    out: Vec<Diagnostic>,
}

impl<'a> Walk<'a> {
    fn of_class(&self, class: &ClassId) -> Option<Vec<&'a Symbol>> {
        self.columns.iter().find(|(name, _)| *name == class).map(|(_, times)| times.clone())
    }

    fn of_receiver(&self, recv: Option<&Expr>, owner: Option<&ClassId>) -> Vec<&'a Symbol> {
        let class = match recv {
            None => owner.cloned(),
            Some(r) => match (&*r.node, r.ty.as_ref().map(Ty::peel_nilable)) {
                (ExprNode::SelfRef, _) => owner.cloned(),
                (ExprNode::Const { path }, _) => {
                    Some(ClassId(Symbol::from(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::"))))
                }
                (_, Some(Ty::Class { id, .. } | Ty::Relation { of: id })) => Some(id.clone()),
                (_, Some(Ty::Array { elem })) => match elem.peel_nilable() {
                    Ty::Class { id, .. } => Some(id.clone()),
                    _ => None,
                },
                _ => None,
            },
        };
        class.and_then(|c| self.of_class(&c)).unwrap_or_default()
    }

    fn report(&mut self, span: Span, detail: String) {
        self.out.push(Diagnostic::unsupported(span, Some(Symbol::from(self.target)), "time column", detail));
    }

    /// Not `written`: Rails reads a condition's text, and `update_column`'s, in UTC whatever the app's zone.
    fn compared(&mut self, span: Span, name: &Symbol, value: &Expr, owner: Option<&ClassId>) {
        let zoned = std::mem::replace(&mut self.zoned, false);
        self.written(span, name, value, owner);
        self.zoned = zoned;
    }

    fn written(&mut self, span: Span, name: &Symbol, value: &Expr, owner: Option<&ClassId>) {
        if !self.on_its_day(value, owner) {
            self.report(span, format!("`{name}` is a `t.time` column: Rails keeps the time of day it is given on 2000-01-01, and this target would keep the value's own day"));
        }
    }

    fn on_its_day(&self, value: &Expr, owner: Option<&ClassId>) -> bool {
        match &*value.node {
            ExprNode::Lit { value: Literal::Nil } => true,
            // Not in another zone, where Rails reads the text as the zone's.
            ExprNode::Lit { value: Literal::Str { value } } => !self.zoned && value.len() == 26 && value.starts_with("2000-01-01 ") && stored_text(value).is_some(),
            ExprNode::Array { elements, .. } => elements.iter().all(|e| self.on_its_day(e, owner)),
            ExprNode::Send { recv: Some(r), method, args, .. } if matches!(method.as_str(), "utc" | "gm") => {
                matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Time"))
                    && [2000, 1, 1].iter().enumerate().all(|(at, want)| {
                        args.get(at).is_some_and(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Int { value } } if value == want))
                    })
                    // Not 24 hours or a sixtieth second, which Ruby takes on to another day or minute.
                    && args.iter().skip(3).zip([23, 59, 59, 999_999]).all(|(a, most)| {
                        matches!(&*a.node, ExprNode::Lit { value: Literal::Int { value } } if (0..=most).contains(value))
                    })
            }
            ExprNode::Send { recv: Some(r), method, args, .. } if args.is_empty() => self.of_receiver(Some(r), owner).contains(&method),
            _ => false,
        }
    }

    fn pairs(&mut self, args: &[Expr], times: &[&Symbol], owner: Option<&ClassId>, compared: bool) {
        for arg in args {
            match &*arg.node {
                ExprNode::Hash { entries, .. } => {
                    for (key, value) in entries {
                        if let Some(name) = name_of(key).filter(|n| times.contains(&n)) {
                            if compared {
                                self.compared(key.span, &name, value, owner);
                            } else {
                                self.written(key.span, &name, value, owner);
                            }
                        }
                    }
                }
                ExprNode::Array { elements, .. } => self.pairs(elements, times, owner, compared),
                _ => {}
            }
        }
    }

    fn visit(&mut self, e: &Expr, owner: Option<&ClassId>) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Attr { recv, name }, value } | ExprNode::OpAssign { target: LValue::Attr { recv, name }, value, .. }
                if self.of_receiver(Some(recv), owner).contains(&name) => {
                self.written(e.span, name, value, owner);
            }
            ExprNode::Assign { target: LValue::Index { recv, index }, value } | ExprNode::OpAssign { target: LValue::Index { recv, index }, value, .. } => {
                if let Some(name) = name_of(index).filter(|n| self.of_receiver(Some(recv), owner).contains(&n)) {
                    self.written(e.span, &name, value, owner);
                }
            }
            ExprNode::Send { recv, method, args, .. } if matches!(method.as_str(), "permit" | "permit!" | "expect") && recv.is_some() => {
                let times: Vec<&Symbol> = self.columns.iter().flat_map(|(_, times)| times.iter().copied()).collect();
                let mut named = Vec::new();
                args.iter().for_each(|a| literal_names(a, &mut named));
                for (span, name) in named {
                    if times.contains(&&name) {
                        self.report(span, format!("`{name}` is a `t.time` column: Rails reads the submitted text as a time on 2000-01-01, and this target would keep it as it is"));
                    }
                }
            }
            ExprNode::Send { recv, method, args, .. } => {
                let times = self.of_receiver(recv.as_ref(), owner);
                if !times.is_empty() {
                    let writer = method.as_str().strip_suffix('=').map(Symbol::from).filter(|n| times.contains(&n));
                    if let (Some(name), [value]) = (writer, args.as_slice()) {
                        self.written(e.span, &name, value, owner);
                    } else if let Some(name) = args.first().and_then(name_of).filter(|n| times.contains(&n))
                        && matches!(method.as_str(), "[]=" | "write_attribute" | "update_attribute" | "update_column")
                        && let Some(value) = args.get(1)
                    {
                        if method.as_str() == "update_column" {
                            self.compared(e.span, &name, value, owner);
                        } else {
                            self.written(e.span, &name, value, owner);
                        }
                    } else if self.zoned && args.is_empty() && times.contains(&method) {
                        self.report(e.span, format!("`{method}` is a `t.time` column, which Rails shows in the app's `config.time_zone` and this target in UTC"));
                    }
                    if self.zoned && matches!(method.as_str(), "pluck" | "pick" | "minimum" | "maximum" | "group" | "read_attribute" | "[]") {
                        for name in args.iter().filter_map(name_of).filter(|n| times.contains(&n)) {
                            self.report(e.span, format!("`{name}` is a `t.time` column, which Rails shows in the app's `config.time_zone` and this target in UTC"));
                        }
                    }
                    // A sort's Hash holds directions.
                    if !matches!(method.as_str(), "order" | "reorder" | "in_order_of" | "group" | "select" | "reselect") {
                        let compared = matches!(
                            method.as_str(),
                            "where" | "not" | "rewhere" | "find_by" | "find_by!" | "exists?" | "update_columns" | "delete_by" | "destroy_by" | "find_sole_by"
                        );
                        self.pairs(args, &times, owner, compared);
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |child| self.visit(child, owner));
    }
}

fn name_of(key: &Expr) -> Option<Symbol> {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

fn literal_names(e: &Expr, out: &mut Vec<(Span, Symbol)>) {
    if let Some(name) = name_of(e) {
        out.push((e.span, name));
    }
    e.node.for_each_child(&mut |child| literal_names(child, out));
}

#[cfg(test)]
mod tests {
    use super::stored_text;

    #[test]
    fn a_clock_written_plainly_is_stored_on_its_day() {
        for (raw, want) in [
            ("9:30", "09:30:00.000000"),
            ("09:30:15", "09:30:15.000000"),
            ("2026-05-06 07:08:09.5", "07:08:09.500000"),
            ("2026-05-06T07:08:09.1234567", "07:08:09.123456"),
        ] {
            assert_eq!(stored_text(raw).as_deref(), Some(format!("2000-01-01 {want}").as_str()), "{raw}");
        }
        for raw in ["", "junk", "3:04 PM", "24:00", "09:60", "09:30.5", "09:30:15.", "09:30Z", "5", "2026-05-06"] {
            assert_eq!(stored_text(raw), None, "{raw}");
        }
    }
}
