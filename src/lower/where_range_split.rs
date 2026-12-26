// Not left in one hash: `scope_chain` renders a Range condition as SQL only as a hash's sole entry, and a Range beside other keys matched nothing.
use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

pub fn apply_where_range_split(app: &mut App, target: crate::build_target::BuildTarget) -> Vec<Diagnostic> {
    use crate::build_target::BuildTarget;
    let ruby_family = matches!(target, BuildTarget::Spinel | BuildTarget::Ruby | BuildTarget::Jruby);
    let mut diags = Vec::new();
    let dates: DateColumns = app
        .models
        .iter()
        .map(|m| (m.name.clone(), m.attributes.fields.iter().filter(|(_, ty)| only(Some(ty), |t| matches!(t, Ty::Date))).map(|(name, _)| name.clone()).collect()))
        .collect();
    super::for_each_hook_body(app, &mut |body| {
        split_mixed_bounds(body, &dates);
        rewrite(body);
        ledger_mixed_ranges(body, &mut diags);
        if !ruby_family {
            ledger_stray_time_ranges(body, false, &mut diags);
        }
    });
    for view in &mut app.views {
        split_mixed_bounds(&mut view.body, &dates);
        rewrite(&mut view.body);
        ledger_mixed_ranges(&view.body, &mut diags);
        if !ruby_family {
            ledger_stray_time_ranges(&mut view.body, false, &mut diags);
        }
    }
    diags
}

// Not left silent on the strict targets: their runtimes build no Range of Times, so `t.all_month` anywhere but a `where`/`find_by` condition value cannot compile there.
fn ledger_stray_time_ranges(expr: &mut Expr, as_condition: bool, diags: &mut Vec<Diagnostic>) {
    if !as_condition && is_all_range(expr) {
        diags.push(super::residue_diagnostic(
            "where_range_split",
            "time_range",
            expr.span,
            "no_time_range_at_runtime",
            "`all_day`/`all_week`/`all_month`/`all_year` grounds only as a `where`/`find_by` condition \
             value on this target; elsewhere it needs a Range of Times, which only the ruby family builds"
                .to_string(),
        ));
    }
    let condition_hash = matches!(&*expr.node,
        ExprNode::Send { method, args, .. }
            if matches!(method.as_str(), "where" | "find_by" | "find_by!")
                && matches!(args.as_slice(), [a] if matches!(&*a.node, ExprNode::Hash { .. })));
    if condition_hash {
        if let ExprNode::Send {
            recv, args, block, ..
        } = &mut *expr.node
        {
            if let Some(r) = recv {
                ledger_stray_time_ranges(r, false, diags);
            }
            if let ExprNode::Hash { entries, .. } = &mut *args[0].node {
                for (k, v) in entries.iter_mut() {
                    ledger_stray_time_ranges(k, false, diags);
                    ledger_stray_time_ranges(v, true, diags);
                }
            }
            if let Some(b) = block {
                ledger_stray_time_ranges(b, false, diags);
            }
        }
        return;
    }
    expr.node
        .for_each_child_mut(&mut |c| ledger_stray_time_ranges(c, false, diags));
}

fn is_all_range(e: &Expr) -> bool {
    let ExprNode::Range { begin: Some(b), .. } = &*e.node else {
        return false;
    };
    matches!(&*b.node,
        ExprNode::Send { recv: Some(r), method, .. }
            if matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "ActiveSupport")
                && method.as_str().starts_with("beginning_of_"))
}

fn rewrite(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut rewrite);
    let ExprNode::Send {
        recv: Some(rel),
        method,
        args,
        block: None,
        ..
    } = &mut *expr.node
    else {
        return;
    };
    if !matches!(method.as_str(), "where" | "find_by" | "find_by!") {
        return;
    }
    let [arg] = &mut args[..] else { return };
    let ExprNode::Hash { entries, kwargs } = &mut *arg.node else {
        return;
    };
    if entries.len() < 2 || !entries.iter().any(|(_, v)| is_range(v)) {
        return;
    }
    let Some(model) = model_of(rel.ty.as_ref()) else {
        return;
    };
    let (mut split, rest): (Vec<_>, Vec<_>) = std::mem::take(entries)
        .into_iter()
        .partition(|(_, v)| is_range(v));
    *entries = if rest.is_empty() {
        vec![split.pop().expect("a range entry")]
    } else {
        rest
    };
    let mut chain = rel.clone();
    for entry in split {
        let span = chain.span;
        let hash = Expr::new(
            span,
            ExprNode::Hash {
                entries: vec![entry],
                kwargs: *kwargs,
            },
        );
        let mut next = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(chain),
                method: Symbol::from("where"),
                args: vec![hash],
                block: None,
                parenthesized: true,
            },
        );
        next.ty = Some(Ty::Relation { of: model.clone() });
        chain = next;
    }
    *rel = chain;
}

type DateColumns = crate::det::HashMap<ClassId, crate::det::HashSet<Symbol>>;

fn only(ty: Option<&Ty>, wanted: fn(&Ty) -> bool) -> bool {
    match ty {
        Some(Ty::Union { variants }) => variants.iter().any(wanted) && variants.iter().all(|v| wanted(v) || matches!(v, Ty::Nil)),
        Some(ty) => wanted(ty),
        None => false,
    }
}

/// A Time given to a date column, as the Date Rails casts it to.
fn cast_to_date(value: &mut Expr) {
    if let ExprNode::Range { begin, end, .. } = &mut *value.node {
        begin.iter_mut().chain(end).for_each(cast_to_date);
    } else if super::time_calendar::is_time_value(value) {
        let nilable = matches!(value.ty, Some(Ty::Union { .. }));
        let time = std::mem::replace(value, Expr::new(value.span, ExprNode::Seq { exprs: Vec::new() }));
        let span = time.span;
        let (cast, ty) = if nilable {
            // Nil stays nil, a bound that is not there.
            (super::time_calendar::active_support_call("date_of_time", vec![time]), Ty::Union { variants: vec![Ty::Date, Ty::Nil].into() })
        } else {
            (ExprNode::Send { recv: Some(time), method: Symbol::from("to_date"), args: Vec::new(), block: None, parenthesized: false }, Ty::Date)
        };
        *value = Expr::new(span, cast);
        value.ty = Some(ty);
    }
}

/// Whether `e` is a Range from a Time to a Date, or the other way. Rails builds one, as its times compare with a date;
/// Ruby's do not, and raise.
fn has_mixed_bounds(e: &Expr) -> bool {
    let ExprNode::Range { begin: Some(begin), end: Some(end), .. } = &*e.node else { return false };
    super::time_calendar::is_time_beside_date(begin, end)
}

/// `where(at: time..date)` as `where(at: time..).where(at: ..date)`, the two conditions the one Range stands for.
fn split_mixed_bounds(expr: &mut Expr, dates: &DateColumns) {
    expr.node.for_each_child_mut(&mut |child| split_mixed_bounds(child, dates));
    let relation = match &*expr.node {
        ExprNode::Send { recv, method, block: None, .. } if matches!(method.as_str(), "where" | "find_by" | "find_by!") => {
            let of = |ty: Option<&Ty>| match ty {
                Some(Ty::Array { elem }) => model_of(Some(elem)),
                ty => model_of(ty),
            };
            recv.as_ref().and_then(|r| of(r.ty.as_ref())).or_else(|| of(expr.ty.as_ref()))
        }
        _ => None,
    };
    // One of no known class is still split: left whole, it raises.
    let chained = matches!(&*expr.node, ExprNode::Send { recv: Some(_), method, block: None, .. } if method.as_str() == "where");
    if relation.is_none() && !chained {
        return;
    }
    let ExprNode::Send { recv, args, .. } = &mut *expr.node else { return };
    let [arg] = &mut args[..] else { return };
    let ExprNode::Hash { entries, kwargs } = &mut *arg.node else { return };
    for (key, value) in entries {
        if let ExprNode::Lit { value: crate::expr::Literal::Sym { value: column } } = &*key.node
            && relation.as_ref().and_then(|model| dates.get(model)).is_some_and(|columns| columns.contains(column))
        {
            cast_to_date(value);
        }
        if !has_mixed_bounds(value) {
            continue;
        }
        // Left to be reported: a date column asks for the Time as its Date, and whether this one is a date column is not known.
        if relation.is_none()
            && !matches!(&*key.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value: column } } if !dates.values().any(|columns| columns.contains(column)))
        {
            continue;
        }
        let ExprNode::Range { begin, exclusive, .. } = &mut *value.node else { continue };
        let from = begin.take();
        let open = Expr::new(value.span, ExprNode::Range { begin: from, end: None, exclusive: *exclusive });
        let hash = Expr::new(value.span, ExprNode::Hash { entries: vec![(key.clone(), open)], kwargs: *kwargs });
        let mut chain = Expr::new(
            value.span,
            ExprNode::Send { recv: recv.take(), method: Symbol::from("where"), args: vec![hash], block: None, parenthesized: true },
        );
        chain.ty = relation.clone().map(|of| Ty::Relation { of });
        *recv = Some(chain);
    }
}

fn ledger_mixed_ranges(expr: &Expr, diags: &mut Vec<Diagnostic>) {
    if has_mixed_bounds(expr) {
        let mut diagnostic = super::residue_diagnostic(
            "where_range_split",
            "mixed_range",
            expr.span,
            "a_range_between_a_time_and_a_date",
            "a Range between a Time and a Date raises here, where Rails' times compare with a date; only the value of a \
             `where` or `find_by` condition is lowered"
                .to_string(),
        );
        diagnostic.severity = crate::diagnostic::Severity::Error;
        diags.push(diagnostic);
    }
    expr.node.for_each_child(&mut |child| ledger_mixed_ranges(child, diags));
}

fn is_range(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Range { .. })
}

fn model_of(ty: Option<&Ty>) -> Option<ClassId> {
    match ty? {
        Ty::Relation { of } => Some(of.clone()),
        Ty::Class { id, args } if args.is_empty() => Some(id.clone()),
        _ => None,
    }
}
