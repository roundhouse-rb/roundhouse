//! Diagnostic walker: collect analyzer diagnostics across the app's typed
//! trees (IR-carried annotations + unresolved/gradual leaf detection) plus the
//! missing-preload coverage pass. Extracted verbatim from `src/analyze/mod.rs`
//! (pure code motion). `diagnose` / `diagnose_with_coverage` are re-exported
//! from `crate::analyze` so external call paths are unchanged.

use crate::App;
use crate::ide::render_ty;
use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::expr::{Expr, ExprNode, LValue, Pattern};
use crate::ty::Ty;
use crate::ident::{ClassId, Symbol};
use crate::det::HashMap;

use super::{ClassInfo, PreloadCoverage};
use super::preload;


/// A project extension's attribute macros (`crate::extensions`) make the
/// attributes they name gradual, so a dispatch on the DSL's value object
/// does not fail at every call site. No target lowers the macro call
/// itself, though: the emitted model drops it, and the attribute reads
/// back as its storage type. So the declaration is the refusal, one error
/// at the root of what used to be a cascade, rather than a clean check
/// over a program that would not run.
fn attribute_macro_refusals(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if app.extensions.attribute_macros.is_empty() {
        return out;
    }
    for model in &app.models {
        for item in &model.body {
            let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, .. } = &*expr.node else { continue };
            if app.extensions.attribute_macro(method.as_str()).is_some() {
                out.push(Diagnostic::unsupported(
                    expr.span,
                    None,
                    method.as_str(),
                    format!(
                        "attribute macro on `{}` from a project extension: its attributes read untyped, and no target lowers the call",
                        model.name.0.as_str()
                    ),
                ));
            }
        }
    }
    out
}

// One error at each declaration, not one per helper call: the helpers stay typed so their callers still infer
/// A `FormBuilder` call the form lowering does not expand. The registry
/// types the whole Rails builder surface (`registry::view`) so a form
/// body types, but `lower::view_to_library` expands only the methods
/// `classify_form_builder_method` names; any other survives into the
/// emit as a literal `form.<method>(…)` with no builder behind it, and
/// the page fails at render. Typed is not supported (invariant 6), so
/// each such call is refused here — as is an expanded field given an
/// option its Rails `render` rewrites and the lowering would pass
/// through as a plain attribute.
fn descends_from_form_builder(app: &App, id: &crate::ident::ClassId) -> bool {
    let mut current = id.clone();
    for _ in 0..32 {
        let Some(parent) = app.library_classes.iter().filter(|c| c.name == current).find_map(|c| c.parent.clone()) else { return false };
        if parent.0.as_str().trim_start_matches("::") == "ActionView::Helpers::FormBuilder" {
            return true;
        }
        current = parent;
    }
    false
}

/// Whether `id` or a builder class between it and Rails' defines `method` itself.
fn builder_defines(app: &App, id: &crate::ident::ClassId, method: &str) -> bool {
    let mut current = id.clone();
    for _ in 0..32 {
        if current.0.as_str().trim_start_matches("::") == "ActionView::Helpers::FormBuilder" {
            return false;
        }
        let mut classes = app.library_classes.iter().filter(|c| c.name == current);
        let Some(class) = classes.next() else { return false };
        if std::iter::once(class).chain(classes).any(|c| c.methods().any(|m| m.name.as_str() == method && m.receiver == crate::dialect::MethodReceiver::Instance)) {
            return true;
        }
        let Some(parent) = app.library_classes.iter().filter(|c| c.name == current).find_map(|c| c.parent.clone()) else { return false };
        current = parent;
    }
    false
}

/// A template's form whose `builder:` is no class name (`builder: compact ? CompactBuilder : nil`), in an app with builders of
/// its own: the form's fields are written at compile time as Rails' builder writes them, so the one chosen never ran.
fn form_builders_chosen_at_render(app: &App) -> Vec<Diagnostic> {
    // The `builder:` of an options Hash, or of one splatted into it (`model: post, **{ builder: … }`).
    fn given_builder(options: &Expr) -> Option<&Expr> {
        match &*options.node {
            ExprNode::KeywordSplat { value } => given_builder(value),
            // The last of two `builder:` keys is the Hash's.
            ExprNode::Hash { entries, .. } => entries.iter().rev().find_map(|(k, v)| match &*k.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "builder" => Some(v),
                _ => None,
            }),
            // How ingest writes the splat; the last one given wins.
            ExprNode::Send { recv: Some(first), method, args, .. } if method.as_str() == "merge" => {
                args.iter().rev().find_map(given_builder).or_else(|| given_builder(first))
            }
            _ => None,
        }
    }
    fn visit(app: &App, expr: &Expr, out: &mut Vec<Diagnostic>) {
        // On nothing, or on a form's builder: another object's `fields(builder: …)` is its own method.
        let on_a_form = |recv: &Option<Expr>| match recv {
            None => true,
            Some(r) => matches!(r.ty.as_ref(), Some(Ty::Class { id, .. })
                if id.0.as_str() == "ActionView::Helpers::FormBuilder" || descends_from_form_builder(app, id)),
        };
        if let ExprNode::Send { recv, method, args, .. } = &*expr.node
            && matches!(method.as_str(), "form_with" | "form_for" | "fields_for" | "fields")
            && on_a_form(recv)
            // An app's own `fields` is no form's.
            && !(recv.is_none() && (app.helper_method_index.contains_key(method) || app.view_visible_controller_methods.contains(method)))
        {
            for arg in args {
                let chosen = given_builder(arg).filter(|v| !matches!(&*v.node, ExprNode::Const { .. } | ExprNode::Lit { value: crate::expr::Literal::Nil }));
                if let Some(value) = chosen {
                    out.push(Diagnostic::unsupported(
                        value.span,
                        None,
                        "form builder",
                        format!("`{method}` with a `builder:` chosen at render: the form's fields are written at compile time, which needs the class by name"),
                    ));
                }
            }
        }
        expr.node.for_each_child(&mut |child| visit(app, child, out));
    }
    let mut out = Vec::new();
    if app.library_classes.iter().any(|c| descends_from_form_builder(app, &c.name)) {
        app.views.iter().for_each(|view| visit(app, &view.body, &mut out));
    }
    out
}

fn unlowered_form_builder_calls(app: &App) -> Vec<Diagnostic> {
    type Overrides = crate::det::HashMap<String, crate::det::HashSet<String>>;
    fn visit(app: &App, overrides: &Overrides, expr: &Expr, out: &mut Vec<Diagnostic>) {
        let overridden = |id: &crate::ident::ClassId, m: &str| overrides.get(id.0.as_str()).is_some_and(|o| o.contains(m));
        let field_id_lowered = |args: &[Expr]| -> bool {
            if args.is_empty() {
                return false;
            }
            let pos = match args.last().map(|a| &*a.node) {
                Some(ExprNode::Hash { entries, kwargs: true }) => {
                    let only_ns = entries.iter().all(|(k, _)| {
                        matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "namespace")
                    });
                    if only_ns { &args[..args.len() - 1] } else { args }
                }
                _ => args,
            };
            if pos.is_empty()
                || pos.iter().any(|a| {
                    matches!(
                        &*a.node,
                        ExprNode::Hash { kwargs: true, .. }
                            | ExprNode::Splat { .. }
                            | ExprNode::KeywordSplat { .. }
                    )
                })
            {
                return false;
            }
            if app.pins_unresolved_params {
                return true;
            }
            pos.iter().all(|a| {
                matches!(
                    &*a.node,
                    ExprNode::Lit {
                        value: crate::expr::Literal::Str { .. } | crate::expr::Literal::Sym { .. }
                    }
                )
            })
        };
        // A builder class of the app's or a gem's own (`builder: MoneyFormBuilder`): a method the lowering does not
        // expand runs on Rails' builder at request time, which the Ruby family's overlay carries and no other tree.
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*expr.node
            && !expr.span.is_synthetic()
            && let Some(Ty::Class { id, .. }) = &r.ty
            && id.0.as_str() != "ActionView::Helpers::FormBuilder"
            && descends_from_form_builder(app, id)
            && !(method.as_str() == "object" || (method.as_str() == "object_name" && app.pins_unresolved_params))
            && (method.as_str() != "index" || overridden(id, "index"))
            && !(method.as_str() == "field_id" && !overridden(id, "field_id") && field_id_lowered(args))
            && (crate::lower::classify_form_builder_method(method.as_str()).is_none() || overridden(id, method.as_str()))
        {
            out.push(Diagnostic::unsupported(
                expr.span,
                None,
                "custom form builder method",
                format!("`form.{}` is {}'s own method, which runs on Rails' FormBuilder at request time, carried by the Ruby family's runtime only", method.as_str(), id.0.as_str()),
            ));
        }
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*expr.node
            && !expr.span.is_synthetic()
            && let Some(Ty::Class { id, .. }) = &r.ty
            // A builder subclass's stock fields are expanded as the base's; its own methods are reported above.
            && (id.0.as_str() == "ActionView::Helpers::FormBuilder" || descends_from_form_builder(app, id))
            && !FORM_BUILDER_HANDLED_ELSEWHERE.contains(&method.as_str())
            // Not served on the strict targets: a url-only form's `object_name` binds Rails' FormBuilder, which only the Ruby family's runtime has.
            && !(method.as_str() == "object_name" && app.pins_unresolved_params)
            && !(method.as_str() == "field_id" && !overridden(id, "field_id") && field_id_lowered(args))
        {
            let base = id.0.as_str() == "ActionView::Helpers::FormBuilder";
            let m = method.as_str();
            if crate::lower::classify_form_builder_method(m).is_none() || overridden(id, m) {
                if !base {
                    expr.node.for_each_child(&mut |child| visit(app, overrides, child, out));
                    return;
                }
                out.push(Diagnostic::unsupported(
                    expr.span,
                    None,
                    "form builder method",
                    format!(
                        "`form.{m}` has no lowering (the form lowering expands label, text_field, text_area, password_field, hidden_field, email_field, url_field, number_field, range_field, search_field, telephone_field/phone_field, color_field, datetime_local_field/datetime_field, date_field, month_field, week_field, time_field, check_box, radio_button, select, collection_select, grouped_collection_select, collection_check_boxes, file_field, rich_text_area, button, submit and fields_for), so the call reaches no method at render"
                    ),
                ));
            } else if let Some(opt) = rewritten_option(m, args) {
                out.push(Diagnostic::unsupported(
                    expr.span,
                    None,
                    "form builder option",
                    format!(
                        "`form.{m}` with `{opt}:` is not modeled: Rails' field rewrites that option when it renders, and the lowering would write it as a plain attribute"
                    ),
                ));
            } else if let Some(kind) = crate::lower::view::temporal_kind(m)
                && let Some(reason) = datetime_local_refusal(app, r.ty.as_ref(), args, kind)
            {
                out.push(Diagnostic::unsupported(
                    expr.span,
                    None,
                    "form builder field",
                    format!("`form.{m}`: {reason}"),
                ));
            } else if m == "collection_check_boxes" || m == "collection_checkboxes" {
                let block = match &*expr.node {
                    ExprNode::Send { block, .. } => block.as_ref(),
                    _ => None,
                };
                if let Some(reason) = crate::lower::view::collection_check_boxes_refusal(args, block) {
                    out.push(Diagnostic::unsupported(expr.span, None, "form builder field", format!("`form.{m}`: {reason}")));
                }
            } else if m == "time_select"
                && let Some(reason) = crate::lower::view::time_select_refusal(args).map(str::to_string).or_else(|| time_select_column_refusal(app, r.ty.as_ref(), args))
            {
                out.push(Diagnostic::unsupported(expr.span, None, "form builder field", format!("`form.time_select`: {reason}")));
            } else if m == "collection_select" || m == "grouped_collection_select" {
                if let Some(reason) = crate::lower::view::collection_select_refusal(args, m == "grouped_collection_select") {
                    out.push(Diagnostic::unsupported(expr.span, None, "form builder field", format!("`form.{m}`: {reason}")));
                }
            }
        }
        expr.node.for_each_child(&mut |child| visit(app, overrides, child, out));
    }
    /// The option of `method`'s call that Rails' `Tags::*#render`
    /// rewrites: `NumberField` (and `RangeField`) turn `in:`/`within:`
    /// into `min`/`max`; `SearchField` expands `autosave:`/`onsearch:`;
    /// `DatetimeLocalField` reparses `min:`/`max:` and reads
    /// `include_seconds:`. A range written out with an end to read is lowered (`form_builder::range_bounds`).
    fn rewritten_option(method: &str, args: &[Expr]) -> Option<&'static str> {
        let rewritten: &[&'static str] = match method {
            "number_field" | "range_field" => &["in", "within"],
            "search_field" => &["autosave", "onsearch"],
            // `min:` and `max:` are `datetime_local_refusal`'s.
            "datetime_local_field" | "datetime_field" | "time_field" => &["include_seconds"],
            _ => return None,
        };
        let (_, opts) = crate::lower::classify_form_builder_args(args);
        opts?.iter().find_map(|(k, v)| {
            if let ExprNode::Range { begin: Some(_), end: Some(end), exclusive } = &*v.node
                && (!exclusive || matches!(&*end.node, ExprNode::Lit { value: crate::expr::Literal::Int { .. } }))
            {
                return None;
            }
            let key = match &*k.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str(),
                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.as_str(),
                _ => return None,
            };
            rewritten.iter().find(|o| **o == key).copied()
        })
    }
    // A `fields_for` block's builder is the outer form's class in Rails, though the analysis types one inside another as
    // the base: carry the class in, and report an override called on it as the outer level's is.
    fn nested(expr: &Expr, overrides: &Overrides, scope: &[(Symbol, crate::ident::ClassId)], out: &mut Vec<Diagnostic>) {
        // A block that binds a name again (`others.each do |child|`) hides the builder of that name inside it.
        if let ExprNode::Lambda { params, body, .. } = &*expr.node
            && scope.iter().any(|(n, _)| params.contains(n))
        {
            let inner: Vec<_> = scope.iter().filter(|(n, _)| !params.contains(n)).cloned().collect();
            nested(body, overrides, &inner, out);
            return;
        }
        let class_of = |r: &Expr| -> Option<crate::ident::ClassId> {
            match &*r.node {
                ExprNode::Var { name, .. } => scope.iter().rev().find(|(n, _)| n == name).map(|(_, c)| c.clone()),
                _ => None,
            }
            .or_else(|| match &r.ty {
                Some(Ty::Class { id, .. }) if overrides.contains_key(id.0.as_str()) => Some(id.clone()),
                _ => None,
            })
        };
        if let ExprNode::Send { recv: Some(r), method, block, .. } = &*expr.node
            && let Some(class) = class_of(r)
        {
            let typed_as_it = matches!(&r.ty, Some(Ty::Class { id, .. }) if *id == class);
            if !typed_as_it && !expr.span.is_synthetic() && overrides.get(class.0.as_str()).is_some_and(|o| o.contains(method.as_str())) {
                out.push(Diagnostic::unsupported(
                    expr.span,
                    None,
                    "custom form builder method",
                    format!("`form.{}` is {}'s own method, which runs on Rails' FormBuilder at request time, carried by the Ruby family's runtime only", method.as_str(), class.0.as_str()),
                ));
            }
            if method.as_str() == "fields_for"
                && let Some(b) = block
                && let ExprNode::Lambda { params, body, .. } = &*b.node
                && let Some(param) = params.first()
            {
                let mut inner = scope.to_vec();
                inner.push((param.clone(), class));
                nested(body, overrides, &inner, out);
                if let ExprNode::Send { recv, args, .. } = &*expr.node {
                    for e in recv.iter().chain(args.iter()) {
                        nested(e, overrides, scope, out);
                    }
                }
                return;
            }
        }
        expr.node.for_each_child(&mut |c| nested(c, overrides, scope, out));
    }
    // Rails adds the persisted child's hidden id unless the body wrote it at render; one written only under a
    // condition is known then, and the lowering decides at compile time.
    fn conditional_hidden_id(e: &Expr, param: &Symbol, under: bool) -> bool {
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node
            && under
            && method.as_str() == "hidden_field"
            && matches!(&*r.node, ExprNode::Var { name, .. } if name == param)
            && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) if value.as_str() == "id")
        {
            return true;
        }
        let branch = under || matches!(&*e.node, ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::While { .. } | ExprNode::BoolOp { .. } | ExprNode::Lambda { .. });
        let mut found = false;
        e.node.for_each_child(&mut |c| found |= conditional_hidden_id(c, param, branch));
        found
    }
    fn nested_attributes_fields(nested: &crate::det::HashMap<(String, String), bool>, expr: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. } = &*expr.node
            && method.as_str() == "fields_for"
            && let Some(Ty::Class { args: tyargs, .. }) = &r.ty
            && let [Ty::Class { id: model, .. }] = tyargs.as_slice()
            && let Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value: assoc } }) = args.first().map(|a| &*a.node)
            && nested.contains_key(&(model.0.as_str().to_string(), assoc.as_str().to_string()))
            && let ExprNode::Lambda { params, body, .. } = &*b.node
            && let Some(param) = params.first()
            && conditional_hidden_id(body, param, false)
        {
            out.push(Diagnostic::unsupported(
                expr.span,
                None,
                "fields_for nested attributes",
                format!("`fields_for :{}` writes the record's hidden id only under a condition: Rails adds it unless the body wrote it at render, which the lowering decides at compile time", assoc.as_str()),
            ));
        }
        expr.node.for_each_child(&mut |c| nested_attributes_fields(nested, c, out));
    }
    // A `fields_for` builder handed to a partial: the partial calls the object, which only the Ruby family's overlay builds.
    fn nested_builder_renders(expr: &Expr, params: &[Symbol], out: &mut Vec<Diagnostic>) {
        if let ExprNode::Lambda { params: own, body, .. } = &*expr.node
            && params.iter().any(|p| own.contains(p))
        {
            let inner: Vec<_> = params.iter().filter(|p| !own.contains(p)).cloned().collect();
            nested_builder_renders(body, &inner, out);
            return;
        }
        if let ExprNode::Send { method, block: Some(b), .. } = &*expr.node
            && method.as_str() == "fields_for"
            && let ExprNode::Lambda { params: own, body, .. } = &*b.node
            && let Some(param) = own.first()
        {
            let mut inner = params.to_vec();
            inner.push(param.clone());
            nested_builder_renders(body, &inner, out);
            if let ExprNode::Send { recv, args, .. } = &*expr.node {
                for e in recv.iter().chain(args.iter()) {
                    nested_builder_renders(e, params, out);
                }
            }
            return;
        }
        if let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
            && method.as_str() == "render"
            && !expr.span.is_synthetic()
        {
            fn hands(e: &Expr, params: &[Symbol]) -> bool {
                match &*e.node {
                    ExprNode::Var { name, .. } => params.contains(name),
                    ExprNode::Hash { entries, .. } => entries.iter().any(|(_, v)| hands(v, params)),
                    _ => false,
                }
            }
            if args.iter().any(|a| hands(a, params)) && !crate::lower::hands_builder_names(expr) {
                // The Ruby family builds Rails' FormBuilder for it, which no other tree carries.
                out.push(Diagnostic::unsupported(
                    expr.span,
                    None,
                    "custom form builder method",
                    "a `fields_for` builder handed to a partial is Rails' FormBuilder object at request time, carried by the Ruby family's runtime only".to_string(),
                ));
            }
        }
        expr.node.for_each_child(&mut |c| nested_builder_renders(c, params, out));
    }
    let mut out = Vec::new();
    let overrides = crate::lower::view::form_builder_overrides(app);
    let nested_attributes = crate::lower::view::nested_attribute_associations(app);
    for view in &app.views {
        visit(app, &overrides, &view.body, &mut out);
        nested(&view.body, &overrides, &[], &mut out);
        nested_builder_renders(&view.body, &[], &mut out);
        nested_attributes_fields(&nested_attributes, &view.body, &mut out);
    }
    out
}

/// Why the lowering can't write Rails' value for a `datetime_local_field`
/// call, if it can't. Rails (`Tags::DatetimeField#render`, actionview
/// 8.1.4) writes a String `value:` as given and formats any other value
/// as `%Y-%m-%dT%T`; with no `value:` it formats the record's. A
/// `value:` typed String (or String-or-nil) is therefore written as
/// given, nil writing none, by `push_escaped_attr`. The
/// lowering formats a datetime or date column's stored text, which is the
/// zone's wall time only when the app's zone is UTC, and writes a string
/// column's value as given. `min:`/`max:`/`include_seconds:` are refused
/// with the other rewritten options.
/// Why a `form.time_select` the arguments allow still has no lowering: its record is no known model, its attribute
/// no time or datetime column, or the app shows times in a `config.time_zone` other than UTC, where Rails presents
/// the value in that zone and the lowering writes the stored one.
fn time_select_column_refusal(app: &App, builder: Option<&Ty>, args: &[Expr]) -> Option<String> {
    use crate::schema::ColumnType;
    let (field, _) = crate::lower::classify_form_builder_args(args);
    let field = field?;
    let model = match builder {
        Some(Ty::Class { args, .. }) => match args.as_slice() {
            [Ty::Class { id, .. }] => app.models.iter().find(|m| m.name.0 == id.0),
            _ => None,
        },
        _ => None,
    };
    let Some(model) = model else {
        return Some(format!("the form's record isn't a known model, so `{field}` is no column the lowering reads"));
    };
    let column = app.schema.tables.get(&model.table.0).and_then(|t| t.columns.iter().find(|c| c.name.as_str() == field));
    match column.map(|c| &c.col_type) {
        Some(ColumnType::Time | ColumnType::Clock | ColumnType::DateTime) if crate::emit::ruby::app_presents_time_zoned(app) => {
            Some(format!("`{field}` is shown in the app's `config.time_zone`, and the lowering writes the stored time"))
        }
        Some(ColumnType::Time | ColumnType::Clock | ColumnType::DateTime) => None,
        _ => Some(format!("`{field}` is not a time or datetime column of {}, so its value isn't one the lowering reads", model.name.0)),
    }
}

fn datetime_local_refusal(app: &App, builder: Option<&Ty>, args: &[Expr], kind: &str) -> Option<String> {
    use crate::expr::Literal;
    use crate::schema::ColumnType;
    let (field, opts) = crate::lower::classify_form_builder_args(args);
    if field.is_none() {
        return Some("a field name that is not a Symbol or String literal names no column the lowering can render".to_string());
    }
    if args.len() > 1 && opts.is_none() {
        return Some("options that are not a Hash literal are read by Rails at render, which the lowering doesn't model".to_string());
    }
    if opts.unwrap_or_default().iter().any(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } })) {
        return Some("an option keyed by anything but a Symbol literal is applied by Rails at render, which the lowering reads only as a Symbol key".to_string());
    }
    let option = |name: &str| {
        opts.unwrap_or_default().iter().find_map(|(k, v)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name).then_some(v)
        })
    };
    // A date is one day everywhere; a time is the app zone's, whose wall time `to_s` tells only when that is UTC.
    let formatted = |v: &Expr| {
        crate::lower::view::is_temporal(v.ty.as_ref())
            && (!crate::emit::ruby::app_presents_time_zoned(app) || !holds_time(v.ty.as_ref()))
    };
    for name in ["min", "max"] {
        if let Some(v) = option(name)
            && !formatted(v)
            && !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil })
            && !matches!(&*v.node, ExprNode::Lit { value: Literal::Str { value } } if already_formatted(kind, value) || iso_moment(value))
            && (matches!(&*v.node, ExprNode::Lit { .. }) || !reparsed_bound(kind, v))
        {
            return Some(format!("a `{name}:` that is not a date, a time or a String (a literal one in ISO 8601) is read by Rails at render in a form the lowering doesn't model"));
        }
    }
    let value = option("value");
    if let Some(v) = value {
        // A String (or nil) is Rails' value as given (nil writes none), whether literal or read;
        // anything else Rails formats at render.
        let string_or_nil = matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Nil })
            || matches!(v.ty.as_ref(), Some(Ty::Str))
            || matches!(v.ty.as_ref(), Some(Ty::Union { variants }) if variants.iter().all(|t| matches!(t, Ty::Str | Ty::Nil)));
        return (!string_or_nil && !formatted(v))
            .then(|| "a `value:` that is not a String, a date or a time (or nil) is formatted by Rails at render, which the lowering doesn't model".to_string());
    }
    let field = field?;
    let model = match builder {
        Some(Ty::Class { args, .. }) => match args.as_slice() {
            [Ty::Class { id, .. }] => app.models.iter().find(|m| m.name.0 == id.0),
            _ => None,
        },
        _ => None,
    };
    let Some(model) = model else {
        return Some(format!("the form's record isn't a known model, so the type of `{field}` that decides Rails' value is unknown"));
    };
    let column = app.schema.tables.get(&model.table.0).and_then(|t| t.columns.iter().find(|c| c.name.as_str() == field));
    match column.map(|c| &c.col_type) {
        Some(ColumnType::DateTime | ColumnType::Time | ColumnType::Clock) if crate::emit::ruby::app_presents_time_zoned(app) => Some(format!(
            "`{field}` is shown in the app's `config.time_zone`, and the lowering writes the stored UTC time"
        )),
        Some(ColumnType::DateTime | ColumnType::Date | ColumnType::String { .. } | ColumnType::Text) => None,
        Some(ColumnType::Time | ColumnType::Clock) if kind == "time" => None,
        Some(_) => Some(format!("`{field}` is not a datetime, date or string column, so its value isn't one the lowering formats")),
        None => Some(format!("`{field}` is not a column of {}, so its value isn't one the lowering formats", model.name.0)),
    }
}

fn holds_time(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Time) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|t| matches!(t, Ty::Time)),
        _ => false,
    }
}

// Not a literal already in the field's format, which every target writes as it is.
pub(crate) fn reparsed_bound(kind: &str, value: &Expr) -> bool {
    use crate::expr::Literal;
    match &*value.node {
        ExprNode::Lit { value: Literal::Str { value } } => !already_formatted(kind, value),
        ExprNode::Lit { .. } => false,
        _ => match value.ty.as_ref() {
            Some(Ty::Str) => true,
            Some(Ty::Union { variants }) => {
                variants.contains(&Ty::Str) && variants.iter().all(|t| matches!(t, Ty::Str | Ty::Nil))
            }
            _ => false,
        },
    }
}

// Not whatever `DateTime.parse` reads: Spinel's tree has only `temporal_bound_text`'s forms.
fn iso_moment(text: &str) -> bool {
    let Some(day) = text.get(..10) else { return false };
    let clock = match text.get(10..).and_then(|rest| rest.strip_prefix(['T', ' '])) {
        None if text.len() == 10 => "00:00:00".to_string(),
        Some(clock) if clock.len() == 5 => format!("{clock}:00"),
        Some(clock) => clock.to_string(),
        None => return false,
    };
    already_formatted("datetime-local", &format!("{day}T{clock}"))
}

/// Whether a written-out `min:` or `max:` is what Rails' reparse would write again: the format's shape, and a day and an
/// hour there are. Never a month's: `DateTime.parse` reads no `2026-11`, and Rails then writes no bound.
fn already_formatted(kind: &str, text: &str) -> bool {
    let shape = match kind {
        "date" => "0000-00-00",
        "datetime-local" => "0000-00-00T00:00:00",
        "week" => "0000-W00",
        "time" => "00:00:00.000",
        _ => return false,
    };
    if text.len() != shape.len() || !text.bytes().zip(shape.bytes()).all(|(c, s)| if s == b'0' { c.is_ascii_digit() } else { c == s }) {
        return false;
    }
    let number = |at: usize, len: usize| text[at..at + len].parse::<u32>().unwrap_or(0);
    let clock = |at: usize| number(at, 2) < 24 && number(at + 3, 2) < 60 && number(at + 6, 2) < 60;
    let day = || {
        let (year, month) = (number(0, 4), number(5, 2));
        let last = match month {
            4 | 6 | 9 | 11 => 30,
            2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
            2 => 28,
            _ => 31,
        };
        (1..=12).contains(&month) && (1..=last).contains(&number(8, 2))
    };
    match kind {
        "date" => day(),
        "datetime-local" => day() && clock(11),
        // Not week 53, which only some years have.
        "week" => (1..=52).contains(&number(6, 2)),
        _ => clock(0),
    }
}

/// The `form.datetime_local_field` calls whose value is a datetime or
/// date column's, read from the record (no `value:`): what
/// `ViewHelpers.datetime_local_value_attr` formats from the column's
/// text. `project::report_datetime_local_reads` refuses them on the
/// targets whose runtime reads the column as anything else.
pub(crate) fn datetime_local_time_reads(app: &App) -> Vec<(crate::span::Span, Symbol, bool)> {
    fn visit(app: &App, expr: &Expr, out: &mut Vec<(crate::span::Span, Symbol, bool)>) {
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*expr.node
            && !expr.span.is_synthetic()
            && let Some(kind) = crate::lower::view::temporal_kind(method.as_str())
            && let Some(Ty::Class { id, args: model, .. }) = &r.ty
            && (id.0.as_str() == "ActionView::Helpers::FormBuilder"
                || (descends_from_form_builder(app, id) && !builder_defines(app, id, method.as_str())))
        {
            let (field, opts) = crate::lower::classify_form_builder_args(args);
            let has_value = opts.unwrap_or_default().iter().any(|(k, _)| {
                matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "value")
            });
            let column = match (field, model.as_slice()) {
                (Some(field), [Ty::Class { id, .. }]) => app
                    .models
                    .iter()
                    .find(|m| m.name.0 == id.0)
                    .and_then(|m| app.schema.tables.get(&m.table.0))
                    .and_then(|t| t.columns.iter().find(|c| c.name.as_str() == field)),
                _ => None,
            };
            let given = opts.unwrap_or_default().iter().any(|(k, v)| {
                let ExprNode::Lit { value: crate::expr::Literal::Sym { value: name } } = &*k.node else { return false };
                (matches!(name.as_str(), "value" | "min" | "max") && crate::lower::view::is_temporal(v.ty.as_ref()))
                    || (matches!(name.as_str(), "min" | "max") && reparsed_bound(kind, v))
            });
            let read = !has_value
                && column.is_some_and(|c| {
                    matches!(c.col_type, crate::schema::ColumnType::DateTime | crate::schema::ColumnType::Date | crate::schema::ColumnType::Time | crate::schema::ColumnType::Clock)
                });
            if given || read {
                // Measured off the ruby family for the first of these alone, and for a column's own value.
                out.push((expr.span, method.clone(), given || kind != "datetime-local"));
            }
        }
        expr.node.for_each_child(&mut |child| visit(app, child, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(app, &view.body, &mut out);
    }
    out
}

/// A `render … do … end` in a view. The view lowering captures the block
/// into a String and passes it as the partial's yielded body
/// (`render "x" do`, `render layout: "x" do`), which is Rails' answer only
/// when the partial yields once, at its top level: Rails runs the block at
/// each `yield` (a partial yielding twice renders `1|2`). The body rides
/// the partial's record slot, so a partial with strict locals, or one
/// reading (or passed) its dir-convention record local, would see the
/// body there. Those are refused, as is any other block-form render
/// (`render partial: "x", locals: … do` raises in Rails).
/// A view's `render partial: <computed>` (maybe's `render partial: permitted_import_configuration_path(@import)`): the
/// lowering dispatches a runtime name only over the pool a controller assigns an ivar, so this one was emitted as a bare
/// `render(…)` in the view's module, which has no such method, and the page raised.
fn unmodeled_computed_partial_renders(app: &App) -> Vec<Diagnostic> {
    use crate::lower::view::classify_render_partial;
    fn computed(args: &[Expr]) -> bool {
        let Some(ExprNode::Hash { entries, .. }) = args.first().map(|a| &*a.node) else { return false };
        entries.iter().any(|(k, v)| {
            matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "partial")
                && !matches!(&*v.node, ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. })
        })
    }
    fn visit(e: &Expr, unreachable: bool, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node
            && method.as_str() == "render"
            && !e.span.is_synthetic()
            && computed(args)
            && classify_render_partial(None, method.as_str(), args, None, &|_| true, &|_| true).is_none()
        {
            let why = "the partial's name is computed when the page renders, and the lowering dispatches a runtime name only over the partials a controller assigns an ivar";
            let mut d = Diagnostic::unsupported(e.span, None, "render of a computed partial", why);
            // A template no request reaches keeps it as a warning, as the other render reports do.
            if unreachable {
                d.severity = crate::diagnostic::Severity::Warning;
            }
            out.push(d);
        }
        e.node.for_each_child(&mut |c| visit(c, unreachable, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(&view.body, app.unreachable_views.contains(&view.name), &mut out);
    }
    out
}

/// A view's `render` of an object (`render(Widget.new)`) that is not known to render itself: Rails asks the object to
/// (`render_in(view_context)`), which only `lower::renderable` models, for an object typed as answering it. Left alone it was emitted as a bare `render(…)` in the
/// view's module, which has no such method, so it raised when the page rendered.
fn unmodeled_object_renders(app: &App) -> Vec<Diagnostic> {
    use crate::lower::view::classify_render_partial;
    fn visit(app: &App, e: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node
            && method.as_str() == "render"
            && crate::lower::renderable::rendered_object(app, e).is_none()
            && !e.span.is_synthetic()
            && let Some(first) = args.first()
            && matches!(&*first.node, ExprNode::Send { .. } | ExprNode::Const { .. })
            && classify_render_partial(None, method.as_str(), args, None, &|_| true, &|_| false).is_none()
        {
            let why = "Rails asks the object to render itself (`render_in(view_context)`), and this object is not known to answer it";
            out.push(Diagnostic::unsupported(e.span, None, "render of an object", why));
        }
        e.node.for_each_child(&mut |c| visit(app, c, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(app, &view.body, &mut out);
    }
    out
}

/// `form_with model: route` where `route` holds a list (`[:admin, @article]`): the form lowering reads the scope
/// and the record from a literal list's elements, and would otherwise take the list itself for the record.
fn unlowered_form_record_lists(app: &App) -> Vec<Diagnostic> {
    fn is_list(ty: &Ty) -> bool {
        match ty {
            Ty::Array { .. } | Ty::Tuple { .. } => true,
            Ty::Union { variants } => variants.iter().any(is_list),
            _ => false,
        }
    }
    fn visit(e: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node
            && matches!(method.as_str(), "form_with" | "form_for")
            && !e.span.is_synthetic()
        {
            let model = if method.as_str() == "form_with" {
                args.iter().find_map(|a| match &*a.node {
                    ExprNode::Hash { entries, .. } => entries.iter().find_map(|(k, v)| {
                        matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "model")
                            .then_some(v)
                    }),
                    _ => None,
                })
            } else {
                args.first()
            };
            if let Some(model) = model
                && !matches!(&*model.node, ExprNode::Array { .. })
                && model.ty.as_ref().is_some_and(is_list)
            {
                out.push(Diagnostic::unsupported(
                    model.span,
                    None,
                    "form record list",
                    "a form whose record is a list held in a local or partial local (`[:admin, @article]`) cannot be lowered: the lowering reads the route scope and the record from a literal list's elements, and would take the list itself for the record",
                ));
            }
        }
        e.node.for_each_child(&mut |c| visit(c, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(&view.body, &mut out);
    }
    out
}

fn unmodeled_block_renders(app: &App) -> Vec<Diagnostic> {
    use crate::lower::view::{classify_render_partial, RenderPartial};
    // Bare `yield`s, and whether any sits inside a loop: a `while`, or the
    // block of a method that runs it per element. A block run once
    // (`form_with … do |form|`, `content_tag … do`) yields once, and a
    // `case` runs one arm (a partial's locale templates, merged into a
    // `case I18n.locale`), so it yields as often as each arm does when
    // they all agree.
    fn yields(e: &Expr, nested: bool, count: &mut usize, in_block: &mut bool) {
        fn pattern_yields(p: &Pattern, nested: bool, count: &mut usize, in_block: &mut bool) {
            match p {
                Pattern::Expr { expr } => yields(expr, nested, count, in_block),
                Pattern::Array { elems, .. } => elems.iter().for_each(|p| pattern_yields(p, nested, count, in_block)),
                Pattern::Record { fields, .. } => fields.iter().for_each(|(_, p)| pattern_yields(p, nested, count, in_block)),
                Pattern::Wildcard | Pattern::Bind { .. } | Pattern::Lit { .. } => {}
            }
        }
        if let ExprNode::Yield { args } = &*e.node
            && args.is_empty()
        {
            *count += 1;
            *in_block |= nested;
        }
        if let ExprNode::Case { scrutinee, arms } = &*e.node {
            yields(scrutinee, nested, count, in_block);
            let mut conditions = 0;
            for arm in arms {
                pattern_yields(&arm.pattern, nested, &mut conditions, in_block);
                if let Some(guard) = &arm.guard {
                    yields(guard, nested, &mut conditions, in_block);
                }
            }
            let mut bodies: Vec<usize> = arms
                .iter()
                .map(|arm| {
                    let mut n = 0;
                    yields(&arm.body, nested, &mut n, in_block);
                    n
                })
                .collect();
            // No `else`: a value no arm matches runs none.
            if !arms.iter().any(|arm| matches!(arm.pattern, Pattern::Wildcard)) {
                bodies.push(0);
            }
            // Arms that disagree (a locale's template that does not yield
            // beside one that does) would run the captured block where Rails
            // doesn't, and so would a yield in a `when` condition, which runs
            // only until an arm matches: counted as more than once, which is
            // refused.
            let agree = bodies.iter().all(|n| *n == bodies[0]);
            *count += if conditions == 0 && agree { bodies[0] } else { 2 };
            return;
        }
        // An `if` runs one branch, so it yields as often as the branch
        // that yields more (a yield in its condition runs every time).
        if let ExprNode::If { cond, then_branch, else_branch } = &*e.node {
            let mut conditions = 0;
            yields(cond, nested, &mut conditions, in_block);
            let (mut then_n, mut else_n) = (0, 0);
            yields(then_branch, nested, &mut then_n, in_block);
            yields(else_branch, nested, &mut else_n, in_block);
            *count += if conditions == 0 { then_n.max(else_n) } else { 2 };
            return;
        }
        let iterates = match &*e.node {
            ExprNode::While { .. } => true,
            ExprNode::Send { method, block: Some(_), .. } => matches!(
                method.as_str(),
                "each" | "each_with_index" | "each_with_object" | "each_slice" | "each_cons" | "each_pair"
                    | "each_key" | "each_value" | "map" | "collect" | "flat_map" | "filter_map" | "select"
                    | "filter" | "reject" | "times" | "upto" | "downto" | "step" | "loop" | "sum" | "inject"
                    | "reduce" | "group_by" | "partition" | "sort_by" | "min_by" | "max_by" | "find_each"
                    | "find_in_batches" | "in_batches" | "cycle" | "zip"
            ),
            _ => false,
        };
        let nested = nested || iterates;
        e.node.for_each_child(&mut |c| yields(c, nested, count, in_block));
    }
    let carrying = crate::lower::view_to_library::yield_carrying_partials(app);
    let reason = |e: &Expr, caller_dir: &str| -> Option<&'static str> {
        let ExprNode::Send { recv, method, args, block: Some(block), .. } = &*e.node else { return None };
        // Not an object that renders itself: the lowering hands the block to its `render_in` (a component's slots).
        if method.as_str() != "render" || recv.is_some() || crate::lower::renderable::rendered_object(app, e).is_some() {
            return None;
        }
        let Some(RenderPartial::LayoutBlock { layout, locals, block }) =
            classify_render_partial(recv.as_ref(), method.as_str(), args, Some(block), &|_| true, &|_| false)
        else {
            return Some("only `render \"partial\"[, locals] do … end` and `render layout: \"partial\" do … end` are modeled (Rails raises for `render partial: …, locals: … do`)");
        };
        if let ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } = &*block.node
            && (!params.is_empty() || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some())
        {
            return Some("a block with parameters is not modeled; the partial's `yield` passes it none");
        }
        let (dir, base) = match layout.rsplit_once('/') {
            Some((d, b)) => (d.to_string(), b.to_string()),
            None => (caller_dir.to_string(), layout.to_string()),
        };
        let full = format!("{dir}/_{base}");
        let partial = app.views.iter().find(|v| v.name.as_str() == full)?;
        let (mut count, mut in_block) = (0, false);
        yields(&partial.body, false, &mut count, &mut in_block);
        if count != 1 || in_block {
            return Some("the partial does not yield exactly once at its top level; Rails runs the block at each `yield`, which a captured string doesn't");
        }
        // The lowering's own answer (its effective record local, every
        // format of the partial): a partial outside it keeps its record
        // (it reads it, or declares strict locals) and takes the captured
        // body by name (`lower::view_to_library::YIELD_BODY`).
        let Some(record) = carrying.get(partial.name.as_str()) else {
            let declares = |p: &crate::dialect::View| {
                p.strict_locals.iter().flatten().any(|l| l.name.as_str() == crate::lower::view_to_library::YIELD_BODY)
                    || crate::lower::view_to_library::reads_local(&p.body, crate::lower::view_to_library::YIELD_BODY)
            };
            if declares(partial) {
                return Some("the partial has its own `yield_body` local, the name a block render passes the captured body in");
            }
            return None;
        };
        let passed = locals.is_some_and(|ls| {
            ls.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == record.as_str()))
        });
        if passed {
            return Some("the partial's yielded body rides its record local, which this render also passes");
        }
        None
    };
    fn visit(e: &Expr, caller_dir: &str, reason: &dyn Fn(&Expr, &str) -> Option<&'static str>, out: &mut Vec<Diagnostic>) {
        if !e.span.is_synthetic()
            && let Some(why) = reason(e, caller_dir)
        {
            out.push(Diagnostic::unsupported(e.span, None, "render with a block", why));
        }
        e.node.for_each_child(&mut |c| visit(c, caller_dir, reason, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        let dir = view.name.as_str().rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        visit(&view.body, dir, &reason, &mut out);
    }
    out
}

/// A `current_page?` that `ingest::current_page` left as written: Rails
/// answers it through `url_for(options)` (an options hash, or
/// `check_parameters:`/`method:`), which the runtime does not model.
fn unlowered_current_page(app: &App) -> Vec<Diagnostic> {
    // The app's own `current_page?` is a call like any other.
    fn visit(expr: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: None, method, .. } = &*expr.node
            && method.as_str() == "current_page?"
            && expr.decisions & crate::expr::APP_HELPER_CALL == 0
            && !expr.span.is_synthetic()
        {
            let reason = "only a path or URL argument is modeled (not an options hash, a splat, `check_parameters:` or `method:`)";
            out.push(Diagnostic::unsupported(expr.span, None, "current_page?", reason));
        }
        // `ingest::current_page` rewrites before types: a path analysis
        // can't type as a String (a record, which Rails passes to
        // `url_for`; a Hash; a value that may be nil) would reach the
        // runtime's `path.bytes`.
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*expr.node
            && method.as_str() == "current_page_match?"
            && matches!(&*r.node, ExprNode::Const { path } if path.len() == 2 && path[0].as_str() == "ActionView" && path[1].as_str() == "ViewHelpers")
            && args.get(4).is_some_and(|path| !matches!(path.ty, Some(crate::ty::Ty::Str)))
            && !expr.span.is_synthetic()
        {
            let reason = "its argument is not known to be a String path or URL; a record or an options hash goes through Rails' `url_for`, which is not modeled";
            out.push(Diagnostic::unsupported(expr.span, None, "current_page?", reason));
        }
        expr.node.for_each_child(&mut |child| visit(child, out));
    }
    let mut out = Vec::new();
    crate::ingest::current_page::for_each_view_context_body(app, &mut |body| visit(body, &mut out));
    out
}

/// `stylesheet_link_tag` in an `app/helpers` method that
/// `tag_builder::rewrite_stylesheet_link_tag` leaves as written: a Symbol
/// name (a stylesheet group a view expands from its stylesheet list, which
/// a helper doesn't have) or arguments other than a name and an optional
/// literal options hash. Nothing answers the bare call in a helper module.
/// An app's own `stylesheet_link_tag` is a call like any other.
fn helper_stylesheet_link_tags(app: &App) -> Vec<Diagnostic> {
    fn visit(expr: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node
            && method.as_str() == "stylesheet_link_tag"
            && expr.decisions & crate::expr::APP_HELPER_CALL == 0
            && !expr.span.is_synthetic()
        {
            let opaque = |e: &Expr| {
                matches!(
                    &*e.node,
                    ExprNode::Splat { .. }
                        | ExprNode::KeywordSplat { .. }
                        | ExprNode::ForwardArgs
                        | ExprNode::ForwardKeywords
                        | ExprNode::ForwardKeywordsWithPairs { .. }
                )
            };
            let shape_ok = match &args[..] {
                [n] => !opaque(n) && !matches!(&*n.node, ExprNode::Hash { .. }),
                [n, o] => {
                    !opaque(n)
                        && matches!(&*o.node, ExprNode::Hash { entries, .. } if !entries.iter().any(|(k, v)| opaque(k) || opaque(v)))
                }
                _ => false,
            };
            let symbol = args.first().is_some_and(|n| matches!(&*n.node, ExprNode::Lit { value: crate::expr::Literal::Sym { .. } }));
            // A block: Rails' helper takes none, and the lowering leaves it.
            if !shape_ok || symbol || block.is_some() {
                let reason = if symbol {
                    "in a helper method, a Symbol names a stylesheet group (`:app`, `:all`) that only a view expands; pass the stylesheet's name"
                } else {
                    "in a helper method, only a stylesheet name and an optional literal options hash are modeled"
                };
                out.push(Diagnostic::unsupported(expr.span, None, "stylesheet_link_tag", reason));
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, out));
    }
    let mut out = Vec::new();
    for lc in app.library_classes.iter().filter(|lc| app.helper_modules.contains(&lc.name)) {
        for method in lc.methods() {
            for default in method.params.iter().filter_map(|p| p.default.as_ref()) {
                visit(default, &mut out);
            }
            visit(&method.body, &mut out);
        }
    }
    out
}

/// A `time_tag` that `ingest::time_tag` left as written, with the reason
/// its `lowering` gives (no text argument and no block, whose text Rails
/// makes with `I18n.l(t, format: …)`, or a shape it does not model).
/// Nothing else answers the call, so it is refused rather than reaching
/// the emit.
fn unlowered_time_tags(app: &App) -> Vec<Diagnostic> {
    // The app's own `time_tag` is a call like any other.
    if crate::ingest::time_tag::app_defines_time_tag(app) {
        return Vec::new();
    }
    fn visit(expr: &Expr, unreachable: bool, out: &mut Vec<Diagnostic>) {
        if !expr.span.is_synthetic()
            && let Some(Err(reason)) = crate::ingest::time_tag::lowering(expr)
        {
            let mut d = Diagnostic::unsupported(expr.span, None, "time_tag", reason);
            if unreachable {
                d.severity = crate::diagnostic::Severity::Warning;
            }
            out.push(d);
        }
        expr.node.for_each_child(&mut |child| visit(child, unreachable, out));
    }
    let mut out = Vec::new();
    // A template no request reaches keeps its errors as warnings, found by its name.
    for view in &app.views {
        visit(&view.body, app.unreachable_views.contains(&view.name), &mut out);
    }
    for lc in &app.library_classes {
        for method in lc.methods() {
            visit(&method.body, false, &mut out);
        }
    }
    out
}

/// `joins(:assoc)` (or a left join) of an association whose scope renders
/// no ON clause here (`AssocRegistry::join_scope_unrenderable`: an enum
/// Symbol, `where.not`, a SQL string, an Array or a Range): the lowering
/// can't write its join, and the runtime would raise on it. Rails puts the
/// scope in the ON clause, so joining without it would answer rows the
/// scope excludes. Refused where it is written instead.
fn unrenderable_association_joins(app: &App) -> Vec<Diagnostic> {
    let registry = crate::lower::scope_chain::build_assoc_registry(&app.models);
    if !app.models.iter().any(|m| {
        m.associations().any(|a| registry.join_scope_unrenderable(&m.name, a.name()))
    }) {
        return Vec::new();
    }
    let model_of = |recv: &Expr| -> Option<ClassId> {
        match (&*recv.node, recv.ty.as_ref()) {
            (_, Some(Ty::Relation { of })) => Some(of.clone()),
            // A query chain types as an Array of its model (`ty.rs`).
            (_, Some(Ty::Array { elem })) => match &**elem {
                Ty::Class { id, .. } if app.models.iter().any(|m| &m.name == id) => Some(id.clone()),
                _ => None,
            },
            (ExprNode::Const { path }, _) => {
                let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                app.models.iter().find(|m| m.name.0.as_str() == name).map(|m| m.name.clone())
            }
            _ => None,
        }
    };
    let mut out = Vec::new();
    fn visit(
        expr: &Expr,
        model_of: &dyn Fn(Option<&Expr>) -> Option<ClassId>,
        registry: &crate::lower::scope_chain::AssocRegistry,
        out: &mut Vec<Diagnostic>,
    ) {
        if let ExprNode::Send { recv, method, args, .. } = &*expr.node
            && matches!(method.as_str(), "joins" | "joins!" | "left_joins" | "left_outer_joins" | "left_outer_joins!")
            && let Some(model) = model_of(recv.as_ref())
        {
            // Each association a join spec names, with the model it is
            // declared on: a nested hash's associations are the
            // preceding association target's (`joins(trees: :branches)`).
            fn names<'e>(
                model: &ClassId,
                spec: &'e Expr,
                registry: &crate::lower::scope_chain::AssocRegistry,
                out: &mut Vec<(ClassId, &'e Expr)>,
            ) {
                match &*spec.node {
                    ExprNode::Array { elements, .. } => {
                        elements.iter().for_each(|e| names(model, e, registry, out))
                    }
                    ExprNode::Hash { entries, .. } => {
                        for (k, v) in entries {
                            names(model, k, registry, out);
                            if let ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*k.node
                                && let Some(target) = registry.assoc_target(model, value)
                            {
                                names(target, v, registry, out);
                            }
                        }
                    }
                    _ => out.push((model.clone(), spec)),
                }
            }
            let mut named: Vec<(ClassId, &Expr)> = Vec::new();
            args.iter().for_each(|arg| names(&model, arg, registry, &mut named));
            for (model, name) in named {
                if let ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*name.node
                    && registry.join_scope_unrenderable(&model, value)
                {
                    out.push(Diagnostic::unsupported(
                        name.span,
                        None,
                        "association join",
                        format!(
                            "`{}(:{})`: the association's scope doesn't render as SQL here (only hash `where`s of \
                             literals do), so its join can't carry the scope in its ON clause, as Rails' does",
                            method.as_str(),
                            value.as_str(),
                        ),
                    ));
                }
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, model_of, registry, out));
    }
    // An explicit receiver: a model constant or a query chain.
    let explicit = |recv: Option<&Expr>| match recv {
        Some(r) if !matches!(&*r.node, ExprNode::SelfRef) => model_of(r),
        _ => None,
    };
    crate::lower::for_each_emit_body_ref(app, &mut |body| visit(body, &explicit, &registry, &mut out));
    // A model's scopes and class methods: a bare or `self.` join there is
    // on that model (`scope :shady, -> { joins(:shady_trees) }`), and an
    // explicit receiver resolves as anywhere else.
    for model in &app.models {
        let own = |recv: Option<&Expr>| match recv {
            None => Some(model.name.clone()),
            Some(r) if matches!(&*r.node, ExprNode::SelfRef) => Some(model.name.clone()),
            Some(r) => model_of(r),
        };
        for scope in model.scopes() {
            visit(&scope.body, &own, &registry, &mut out);
        }
        for method in model.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Class) {
            visit(&method.body, &own, &registry, &mut out);
        }
    }
    // A body both walks reach reports its join once.
    let mut seen = crate::det::HashSet::default();
    out.retain(|d| seen.insert((d.span, d.message.clone())));
    out
}

/// Not left to the type alone: a grouped calculation typed as a Hash checks clean and then raises or answers other keys.
fn unanswered_grouped_calculations(app: &App) -> Vec<Diagnostic> {
    use crate::expr::Literal;
    let models: HashMap<&crate::ident::ClassId, &crate::dialect::Model> = app.models.iter().map(|m| (&m.name, m)).collect();
    let literal = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(crate::ident::Symbol::from(value.as_str())),
        _ => None,
    };
    // Not any name with a dot: the runtime takes `entries.amount` and raises on `entries.amount * 2`.
    let qualified = |name: &str| {
        let plain = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        name.split_once('.').is_some_and(|(table, column)| plain(table) && plain(column))
    };
    let refusal = |expr: &Expr| -> Option<(&'static str, String)> {
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else { return None };
        let name = match method.as_str() {
            // Lowering's own names for a grouped `sum`, which an emit diagnoses after it.
            "sum" | "group_sum" | "group_sum_integer" => "sum",
            "average" => "average",
            "minimum" => "minimum",
            "maximum" => "maximum",
            // `count` alone: of a column, or of the rows. Not a relation's own `count { … }`.
            "count" | "group_count" | "count_of" | "group_count_of" => "count",
            _ => return None,
        };
        let model = match recv.ty.as_ref()?.peel_nilable() {
            Ty::Relation { of } => *models.get(of)?,
            Ty::Array { elem } => match &**elem {
                Ty::Class { id, .. } => *models.get(id)?,
                _ => return None,
            },
            _ => return None,
        };
        let mut group = crate::lower::group_count::group_in_relation_chain(recv)?;
        let mut group_args: Vec<&Expr> = group.group_args.iter().collect();
        // Not the nearest `group` alone: Rails keys the Hash by each one's columns.
        while let Some(outer) = group.base.and_then(crate::lower::group_count::group_in_relation_chain) {
            group_args.extend(outer.group_args);
            group = outer;
        }
        if name == "average" {
            return Some((name, "no runtime computes a grouped average".to_string()));
        }
        if name != "count" && args.is_empty() {
            return Some((name, "it names no column".to_string()));
        }
        if !matches!(name, "sum" | "count")
            && let Some(column) = args.first().and_then(|arg| literal(arg))
            && !qualified(column.as_str())
            && !model.attributes.fields.is_empty()
            && !model.attributes.fields.contains_key(&column)
            // Not an alias's accessor: the lowering reads its column.
            && !model.methods().any(|m| m.name == column)
        {
            return Some((name, format!("`{column}` is not a column of `{}`", model.name.0)));
        }
        // The Ruby family's runtime answers by label.
        if app.native_library_keywords {
            return None;
        }
        let label = group_args.iter().filter_map(|e| literal(e)).find(|column| model.enums.contains_key(column))?;
        Some((name, format!("Rails keys the Hash by the labels of the enum `{label}`, and the runtime by its stored values")))
    };
    fn visit(expr: &Expr, refusal: &dyn Fn(&Expr) -> Option<(&'static str, String)>, out: &mut Vec<Diagnostic>) {
        if !expr.span.is_synthetic()
            && let Some((name, why)) = refusal(expr)
        {
            out.push(Diagnostic::unsupported(expr.span, None, format!("grouped {name}").as_str(), why));
        }
        expr.node.for_each_child(&mut |child| visit(child, refusal, out));
    }
    let mut out = Vec::new();
    crate::lower::for_each_emit_body_ref(app, &mut |body| visit(body, &refusal, &mut out));
    out
}

/// A `turbo_refresh_method_tag` / `turbo_refresh_scroll_tag` in a
/// template that the view lowering can't fold to its `<meta>` element
/// (`lower::view::turbo_refresh_tag_form` gives the reason). No runtime
/// defines the bare call, so it is refused rather than reaching the emit
/// typed as the String it would have been. An app's own method of that
/// name is a call like any other.
fn unlowered_turbo_refresh_tags(app: &App) -> Vec<Diagnostic> {
    fn visit(app: &App, expr: &Expr, out: &mut Vec<Diagnostic>) {
        if !expr.span.is_synthetic()
            && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
            && matches!(method.as_str(), "turbo_refresh_method_tag" | "turbo_refresh_scroll_tag")
            && !app.helper_method_index.contains_key(method)
            && !app.view_visible_controller_methods.contains(method)
            && let Err(reason) = crate::lower::view::turbo_refresh_tag_form(method.as_str(), args)
        {
            out.push(Diagnostic::unsupported(expr.span, None, method.as_str(), reason));
        }
        expr.node.for_each_child(&mut |child| visit(app, child, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(app, &view.body, &mut out);
    }
    out
}

// Not left to `lower::time_current`'s own report, which is dropped outside an emit.
fn registered_date_formats(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if app.date_format_names.is_empty() {
        return out;
    }
    fn visit(expr: &Expr, app: &App, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*expr.node
            && matches!(method.as_str(), "to_fs" | "to_formatted_s")
            && matches!(recv.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Date))
        {
            let name = match args.first() {
                None => Some("default".to_string()),
                Some(format) => crate::lower::time_current::format_name(format),
            };
            if name.is_some_and(|name| app.date_format_names.contains(&Symbol::from(name))) {
                out.push(Diagnostic::unsupported(expr.span, None, "Date#to_fs", "the app registers this format in `Date::DATE_FORMATS`, which is not lowered"));
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, app, out));
    }
    crate::lower::for_each_hook_body_ref(app, &mut |body| visit(body, app, &mut out));
    for view in &app.views {
        visit(&view.body, app, &mut out);
    }
    out
}

/// A `simple_format` the view lowering leaves as written: any form but
/// `sanitize: false` in a template (`lower::view::simple_format_form`
/// gives the reason), and every call in a library class, which nothing
/// lowers (an `include ActionView::Helpers::TextHelper` there doesn't
/// define it, #1824) outside an app helper. No runtime defines the bare call, so it is refused
/// rather than reaching the emit. The app's own `simple_format` is a call
/// like any other.
fn unlowered_simple_format(app: &App) -> Vec<Diagnostic> {
    let name = Symbol::from("simple_format");
    if app.helper_method_index.contains_key(&name) || app.view_visible_controller_methods.contains(&name) {
        return Vec::new();
    }
    fn visit(expr: &Expr, site: Option<bool>, out: &mut Vec<Diagnostic>) {
        if !expr.span.is_synthetic()
            && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
            && method.as_str() == "simple_format"
        {
            // `Some(unreachable)` for a template, `None` for a library class.
            let reason = match site {
                Some(_) => crate::lower::view::simple_format_form(args).err(),
                None => Some("a library class's `simple_format` is not lowered (only a template's `sanitize: false` form is)"),
            };
            if let Some(reason) = reason {
                let mut d = Diagnostic::unsupported(expr.span, None, "simple_format", reason);
                if site == Some(true) {
                    d.severity = crate::diagnostic::Severity::Warning;
                }
                out.push(d);
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, site, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(&view.body, Some(app.unreachable_views.contains(&view.name)), &mut out);
    }
    // An app helper's runs on CRuby and JRuby (`ViewHelpers.simple_format_text`), and so does one of a module a helper includes.
    let in_a_view = |name: &ClassId| app.helper_modules.contains(name) || app.helper_method_index.values().any(|owner| owner == name);
    for lc in app.library_classes.iter().filter(|lc| !(app.native_object_extend && in_a_view(&lc.name))) {
        for method in lc.methods() {
            visit(&method.body, None, &mut out);
        }
    }
    out
}

/// A call to `pluralize`, `content_tag` or `simple_format` where a
/// controller's `helper_method` of that name isn't served, in every
/// template, by one controller's class-side clone. That is, the name's
/// `helper_method_index` entry is missing, is an app helper's (whose
/// insert overwrites a clone), or is a controller that isn't every app
/// controller or an ancestor of it. The clone doesn't serve every template
/// either when another controller, or a module that isn't an app helper
/// (a concern), defines the name, or another controller marks it with
/// `helper_method`. Rails' `helper_method` calls the method on the
/// controller that renders the template, so a subclass's override wins in
/// its templates, with or without its own `helper_method`. Rails calls the
/// controller's method in the templates that controller and its
/// subclasses render, and the app helper's or ActionView's in the others.
/// Which controller renders a template isn't decided statically (`render
/// template:` reaches any of them), so the call is refused rather than
/// routed one way for every template.
/// A `link_to_if` / `link_to_unless` block parameter shadowing a template
/// local that only an earlier nested body (an `if` branch, a `case` arm)
/// assigned: Ruby keeps that local after the block, and the lowering's
/// save and restore would read it where a compiled target's scope doesn't
/// have it, so the block isn't lowered
/// (`lower::view_to_library::link_to_if_params_shadowing_nested_locals`).
fn link_to_if_params_shadowing_nested_locals(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for view in &app.views {
        for (span, method) in crate::lower::view_to_library::link_to_if_params_shadowing_nested_locals(&view.body) {
            if span.is_synthetic() {
                continue;
            }
            let mut d = Diagnostic::unsupported(
                span,
                None,
                method.as_str(),
                "a `link_to_if`/`link_to_unless` block parameter shadows a template local assigned in an earlier nested block; not modeled".to_string(),
            );
            if app.unreachable_views.contains(&view.name) {
                d.severity = crate::diagnostic::Severity::Warning;
            }
            out.push(d);
        }
    }
    out
}

fn controller_shadowed_view_helpers(app: &App) -> Vec<Diagnostic> {
    // `owner` is `controller` or one of its ancestors.
    let descends = |controller: &crate::dialect::Controller, owner: &ClassId| {
        let mut current = Some(controller);
        let mut seen = crate::det::HashSet::default();
        while let Some(c) = current {
            if c.name == *owner {
                return true;
            }
            if !seen.insert(c.name.0.as_str()) {
                break;
            }
            current = c.parent.as_ref().and_then(|p| app.controllers.iter().find(|o| o.name == *p));
        }
        false
    };
    let names: Vec<&str> = ["pluralize", "content_tag", "simple_format", "turbo_refresh_method_tag", "turbo_refresh_scroll_tag"]
        .into_iter()
        .filter(|n| {
            let name = Symbol::from(*n);
            let overridden = |owner: &ClassId| {
                app.controllers.iter().filter(|c| c.name != *owner).any(|c| {
                    c.actions().any(|a| a.name == name)
                        || crate::lower::controller_to_library::helper_method_marked_names(c).contains(&name)
                }) || app.library_classes.iter().any(|lc| {
                    lc.is_module
                        && !app.helper_modules.contains(&lc.name)
                        && lc.methods().any(|m| m.name == name && matches!(m.receiver, crate::dialect::MethodReceiver::Instance))
                })
            };
            let everywhere = app.helper_method_index.get(&name).is_some_and(|owner| {
                app.controllers.iter().any(|c| c.name == *owner)
                    && app.controllers.iter().all(|c| descends(c, owner))
                    && !overridden(owner)
            });
            app.view_visible_controller_methods.contains(&name) && !everywhere
        })
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    fn visit(expr: &Expr, names: &[&str], unreachable: bool, out: &mut Vec<Diagnostic>) {
        if !expr.span.is_synthetic()
            && let ExprNode::Send { recv: None, method, .. } = &*expr.node
            && names.contains(&method.as_str())
        {
            let mut d = Diagnostic::unsupported(
                expr.span,
                None,
                method.as_str(),
                format!(
                    "a controller's `helper_method :{0}` is called in the templates that controller renders, and an app helper's or ActionView's `{0}` in the others; which controller renders a template isn't decided statically",
                    method.as_str()
                ),
            );
            if unreachable {
                d.severity = crate::diagnostic::Severity::Warning;
            }
            out.push(d);
        }
        expr.node.for_each_child(&mut |child| visit(child, names, unreachable, out));
    }
    let mut out = Vec::new();
    for view in &app.views {
        visit(&view.body, &names, app.unreachable_views.contains(&view.name), &mut out);
    }
    for lc in &app.library_classes {
        for method in lc.methods() {
            visit(&method.body, &names, false, &mut out);
        }
    }
    out
}

/// Builder methods the view lowering serves outside
/// `classify_form_builder_method`.
const FORM_BUILDER_HANDLED_ELSEWHERE: &[&str] = &["object", "index"];

/// A `delegated_type` ingest did not expand (`ingest::delegated_type`
/// fails closed on an option it does not model, or a `types:` list it
/// cannot read). The statement survives as an unknown call that no
/// target emits, so the polymorphic `belongs_to`, its required check
/// and every generated reader would vanish without a word.
fn unexpanded_delegated_types(app: &App) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    for model in &app.models {
        for item in &model.body {
            let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { continue };
            // `self.delegated_type` too, which the expansion does not take.
            let ExprNode::Send { recv, method, .. } = &*expr.node else { continue };
            if recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) {
                continue;
            }
            if method.as_str() != "delegated_type" || out.iter().any(|d| d.span == expr.span) {
                continue;
            }
            out.push(Diagnostic::unsupported(
                expr.span,
                None,
                "delegated_type",
                "not a receiverless call whose options and `types:` list the expansion models (a literal or constant list of class names; `foreign_key`, `foreign_type`, `primary_key`, `optional`, `touch`, `default`, `dependent: :destroy`), so no target defines the association or its readers",
            ));
        }
    }
    out
}

fn devise_refusals(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if app.gem_lock.as_ref().is_some_and(|lock| lock.is_in_repo("devise") || lock.is_source("devise")) {
        return out;
    }
    // A concern's declaration is spliced into each includer: one refusal per written site, naming every model
    let mut sites: Vec<(crate::span::Span, Vec<&str>)> = Vec::new();
    for model in &app.models {
        for item in &model.body {
            let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, .. } = &*expr.node else { continue };
            if method.as_str() != "devise" {
                continue;
            }
            match sites.iter_mut().find(|(span, _)| *span == expr.span) {
                Some((_, models)) => models.push(model.name.0.as_str()),
                None => sites.push((expr.span, vec![model.name.0.as_str()])),
            }
        }
    }
    for (span, models) in sites {
        let scopes: Vec<String> = models
            .iter()
            .map(|name| crate::naming::snake_case(name.rsplit("::").next().unwrap_or("")))
            .collect();
        let named: Vec<String> = models.iter().map(|name| format!("`{name}`")).collect();
        let helpers: Vec<String> = scopes.iter().map(|scope| format!("`current_{scope}`")).collect();
        out.push(Diagnostic::unsupported(
            span,
            None,
            "devise",
            format!(
                "`devise` on {}: {}, the `_signed_in?` and `authenticate_..!` helpers, `sign_in` and the rest are typed so their callers infer, but no target ships Devise or Warden, so each call reaches no method at run time",
                named.join(", "),
                helpers.join(", ")
            ),
        ));
    }
    out
}

// Rewritten in place, not added beside: a transpile runs no attribution, so the site's warning would stay its only finding
fn unshipped_gem_helpers(app: &App, out: &mut Vec<Diagnostic>) {
    let Some(lock) = &app.gem_lock else { return };
    let unshipped = |method: &str| {
        crate::gems::gem_claiming_method(lock, method).filter(|gem| {
            !lock.is_in_repo(gem)
                && !lock.is_source(gem)
                && !app.extensions.runtime_gems.iter().any(|row| row.gem == *gem)
        })
    };
    // Not only a typed app method: one whose body answers no type yet is still the app's, if the call reaches it
    let controller_defines = |controller: &crate::dialect::Controller, method: &str| {
        let mut current = Some(controller);
        let mut seen = crate::det::HashSet::default();
        while let Some(c) = current {
            if !seen.insert(c.name.0.as_str()) {
                break;
            }
            if c.actions().any(|a| a.name.as_str() == method) {
                return true;
            }
            current = c.parent.as_ref().and_then(|p| app.controllers.iter().find(|o| o.name == *p));
        }
        false
    };
    let view_defines = |method: &str| {
        let name = Symbol::from(method);
        app.helper_method_index.contains_key(&name) || app.view_visible_controller_methods.contains(&name)
    };
    fn visit<'a>(
        expr: &'a Expr,
        unshipped: &impl Fn(&str) -> Option<&'static str>,
        sites: &mut Vec<(crate::span::Span, &'static str, &'a Symbol)>,
    ) {
        if let ExprNode::Send { recv, method, .. } = &*expr.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && is_unknown_ty(expr.ty.as_ref())
            && !expr.span.is_synthetic()
            && let Some(gem) = unshipped(method.as_str())
        {
            if !sites.iter().any(|(span, ..)| *span == expr.span) {
                sites.push((expr.span, gem, method));
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, unshipped, sites));
    }
    let mut sites = Vec::new();
    for controller in &app.controllers {
        let in_controller = |method: &str| unshipped(method).filter(|_| !controller_defines(controller, method));
        for action in controller.actions() {
            for default in action.opt_params.iter().map(|(_, d)| d).chain(action.kw_params.iter().filter_map(|(_, d)| d.as_ref())) {
                visit(default, &in_controller, &mut sites);
            }
            visit(&action.body, &in_controller, &mut sites);
        }
    }
    let in_view = |method: &str| unshipped(method).filter(|_| !view_defines(method));
    for view in &app.views {
        visit(&view.body, &in_view, &mut sites);
    }
    let refusal = |span, gem: &str, method: &Symbol| {
        Diagnostic::unsupported(
            span,
            None,
            gem,
            format!(
                "`{}` is a helper of the `{gem}` gem, which roundhouse does not model and no target ships, so the call reaches no method at run time; `source_gems` compiles a gem from its source",
                method.as_str()
            ),
        )
    };
    for d in out.iter_mut() {
        match &d.kind {
            DiagnosticKind::UndefinedFilterTarget { target, .. } => {
                if let Some(gem) = unshipped(target.as_str()) {
                    let target = target.clone();
                    *d = refusal(d.span, gem, &target);
                }
            }
            DiagnosticKind::UnresolvedType { .. } | DiagnosticKind::SendDispatchFailed { .. } => {
                if let Some(i) = sites.iter().position(|(span, ..)| *span == d.span) {
                    let (span, gem, method) = sites.remove(i);
                    *d = refusal(span, gem, method);
                }
            }
            _ => {}
        }
    }
    out.extend(sites.into_iter().map(|(span, gem, method)| refusal(span, gem, method)));
}

/// Walk an analyzed `App` collecting every position where typing failed
/// in a way that matters for downstream typed emission. Does not modify
/// the IR — purely a read pass.
///
/// Scope of what's reported:
/// - Ivar reads whose `ty` remained `Ty::Var(0)`.
/// - Send calls with a concrete receiver type whose method wasn't found.
///
/// Deliberately NOT reported (noise suppression):
/// - Bare-name Sends whose receiver is implicit-self / None. Views without
///   a self_ty call many helpers we don't model (e.g. `csrf_meta_tags`);
///   flagging each would drown real diagnostics. Once helpers land via
///   the dialect registry expansion, this filter can be relaxed.
/// - Sends whose receiver itself is unknown. The root cause is upstream;
///   reporting both duplicates signal.
pub fn diagnose(app: &App) -> Vec<Diagnostic> {
    diagnose_with_coverage(app).0
}

/// Separate controller declarations lower independently, including their
/// dispatchers. They cannot share an output path: keeping the last file loses
/// methods, and concatenating them still replaces the earlier dispatcher.
/// Ingest has already dropped openings that only nest classes.
fn diagnose_controller_output_collisions(app: &App, out: &mut Vec<Diagnostic>) {
    use crate::dialect::ControllerBodyItem as Item;
    let mut groups: crate::det::HashMap<String, Vec<&crate::dialect::Controller>> = Default::default();
    let mut paths = Vec::new();
    for controller in &app.controllers {
        let path = format!(
            "app/controllers/{}.rb",
            crate::naming::underscore(controller.name.0.as_str())
        );
        let group = groups.entry(path.clone()).or_default();
        if group.is_empty() {
            paths.push(path);
        }
        group.push(controller);
    }
    for path in paths {
        let declarations = &groups[&path];
        if declarations.len() < 2 {
            continue;
        }
        // The first source location in declaration order, which is file
        // order: `cache_controller/*.rb` comes before `cache_controller.rb`.
        let span = declarations
            .iter()
            .flat_map(|c| {
                std::iter::once(c.parent_span).chain(c.body.iter().filter_map(|item| match item {
                    Item::Action { action, .. } => Some(action.name_span),
                    Item::Filter { filter, .. } => Some(filter.target_span),
                    Item::ClassMethod { method, .. } => Some(method.body.span),
                    Item::ClassIvarInit { expr, .. } | Item::Unknown { expr, .. } => Some(expr.span),
                    Item::PrivateMarker { .. } => None,
                }))
            })
            .find(|span| !span.is_synthetic())
            .unwrap_or_default();
        let mut names: Vec<&str> = Vec::new();
        for name in declarations.iter().map(|c| c.name.0.as_str()) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let detail = match names.as_slice() {
            [name] => format!(
                "`{name}` is declared in more than one file, and each declaration writes `{path}`; only the last would survive"
            ),
            _ => format!(
                "`{}` {} write `{path}`; only the last would survive",
                names.join("` and `"),
                if names.len() == 2 { "both" } else { "all" }
            ),
        };
        out.push(Diagnostic::unsupported(span, None, "controller output collision", detail));
    }
}

/// What [`diagnose_with_coverage`] collects before the forwarding, private-call,
/// filter-target and preload passes: the diagnostics in the order they are reported.
fn diagnose_head(app: &App) -> Vec<Diagnostic> {
    let mut out = app.routes.diagnostics.clone();
    diagnose_controller_output_collisions(app, &mut out);
    // A `default_url_options` whose path segments the route helpers do not take.
    out.extend(crate::lower::route_param_recall::diagnose(app));
    // Only validated synthesized Alba serializers, with per-constructor
    // evidence; this does not widen the general library diagnostic policy.
    out.extend(super::alba::diagnose(app));
    out.extend(unmodeled_block_renders(app));
    out.extend(unmodeled_object_renders(app));
    out.extend(unlowered_form_record_lists(app));
    out.extend(unmodeled_computed_partial_renders(app));
    out.extend(crate::gems::extension_gem_refusals(app, None));
    // graphql-ruby object types: their bodies, and each `null: false`
    // field's resolved value.
    out.extend(super::graphql::diagnose(app, diagnose_expr));
    out.extend(super::data::diagnose(app));
    out.extend(super::database_identity::diagnose(app));
    out.extend(crate::lower::model_to_library::encrypts_diagnostics(app));
    out.extend(crate::lower::model_to_library::unrolled_loop_diagnostics(app));
    out.extend(crate::lower::secure_token::diagnose(app));
    out.extend(crate::ingest::flash_types::diagnose(app));
    out.extend(route_guard_untyped_sends(app));
    // A support file the class ingest left out, at what failed it.
    out.extend(app.ingest_drops.iter().map(|drop| Diagnostic::ingest_unsupported(drop.span, drop.message.clone())));
    // A test class whose framework base the runtime has no harness for.
    out.extend(app.test_drops.iter().map(|drop| Diagnostic {
        severity: crate::diagnostic::Severity::Warning,
        ..Diagnostic::unsupported(drop.span, None, "test case base", drop.message.clone())
    }));
    out.extend(conditional_declarations_reopened(app));
    out.extend(unsettled_conditional_writes(app));
    // Constructor refusals must also reach executable class constants and
    // parameter defaults, which the ordinary method diagnostic policy omits.
    fn collect_storage_constructors(expr: &Expr, out: &mut Vec<Diagnostic>) {
        if let Some(DiagnosticKind::Unsupported { construct, detail, .. }) = expr.diagnostic()
            && construct.as_str() == "ActiveStorage constructor"
        {
            out.push(Diagnostic::unsupported(expr.span, None, construct.as_str(), detail.clone()));
        }
        expr.node.for_each_child(&mut |child| collect_storage_constructors(child, out));
    }
    crate::lower::for_each_hook_body_ref(app, &mut |body| collect_storage_constructors(body, &mut out));
    // Rubydex's unresolved constants emit refusal stubs. Collect those
    // annotations from support methods/defaults/constants as well, so
    // an emitted raise cannot be hidden by the library diagnostic policy.
    // Restore the nominal-class operator refusal widened by the fork.
    // Primitive/nullable arithmetic keeps the existing library policy.
    fn nominal_class_operand(ty: &Ty) -> bool {
        match ty {
            Ty::Class { .. } => true,
            Ty::Union { variants } => !variants.is_empty() && variants.iter().all(nominal_class_operand),
            _ => false,
        }
    }
    fn collect_constants(expr: &Expr, out: &mut Vec<Diagnostic>) {
        if let Some(kind @ DiagnosticKind::IncompatibleBinop { op, lhs_ty, .. }) = &expr.diagnostic() {
            if nominal_class_operand(lhs_ty) {
            out.push(Diagnostic {
                span: expr.span,
                severity: Diagnostic::default_severity(kind),
                kind: kind.clone(),
                message: format!("`{op}` with incompatible operand types"),
            });
            }
        }
        if matches!(&expr.diagnostic(),
            Some(DiagnosticKind::Unsupported { .. }))
        {
            if let Some(DiagnosticKind::Unsupported { target, construct, detail }) = &expr.diagnostic()
                && construct.as_str() != crate::diagnostic::CONSTRUCTOR_KEYWORD_ARGUMENTS
            {
                let mut d = Diagnostic::unsupported(expr.span, target.clone(), construct.as_str(), detail.clone());
                if expr.decisions & crate::expr::UNCALLED_DEFINER != 0 {
                    d.severity = crate::diagnostic::Severity::Warning;
                }
                out.push(d);
            }
        }
        // Not dropped with the policy's other misses: the typer stamps it only in place of an Object-extension refusal.
        if let Some(kind @ DiagnosticKind::SendDispatchFailed { method, recv_ty }) = &expr.diagnostic() {
            out.push(Diagnostic {
                span: expr.span,
                severity: Diagnostic::default_severity(kind),
                kind: kind.clone(),
                message: format!("no known method `{}` on {}", method.as_str(), render_ty(recv_ty)),
            });
        }
        regexp_call_refusal(expr, out);
        expr.node.for_each_child(&mut |child| collect_constants(child, out));
    }
    // Declaration DSL arguments are handled by the class-body ledger;
    // this pass covers executable support methods and initializers.
    for class in app.library_classes.iter().chain(app.rails_application.iter()) {
        for method in class.methods() {
            if class.name.0.as_str() == crate::ingest::puma_boot::CLASS {
                diagnose_expr_in(&method.body, &mut out, false);
                unchecked_boot_calls(&method.body, method.name_span, &mut out);
            } else {
                collect_constants(&method.body, &mut out);
            }
            for param in &method.params {
                if let Some(default) = &param.default { collect_constants(default, &mut out); }
            }
        }
        for (_, value) in class.constants() { collect_constants(value, &mut out); }
        for call in class.calls() { collect_constants(call, &mut out); }
    }
    // The analyzer resolves model include identities against the registry.
    // Collect that edge's refusal; declaration-marker arguments are metadata
    // handled by the shared model lowerer, rather than executable reads.
    for model in &app.models {
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item {
                if let Some(DiagnosticKind::Unsupported { construct, detail, .. }) = &expr.diagnostic() {
                    if construct.as_str() == "include" {
                        out.push(Diagnostic::unsupported(expr.span, None, "include", detail.clone()));
                    }
                }
            }
        }
    }
    out.extend(attribute_macro_refusals(app));
    out.extend(unlowered_form_builder_calls(app));
    out.extend(form_builders_chosen_at_render(app));
    out.extend(unlowered_current_page(app));
    out.extend(helper_stylesheet_link_tags(app));
    out.extend(unlowered_time_tags(app));
    out.extend(unrenderable_association_joins(app));
    out.extend(unlowered_simple_format(app));
    out.extend(registered_date_formats(app));
    out.extend(unlowered_turbo_refresh_tags(app));
    out.extend(unanswered_grouped_calculations(app));
    out.extend(controller_shadowed_view_helpers(app));
    out.extend(link_to_if_params_shadowing_nested_locals(app));
    out.extend(devise_refusals(app));
    out.extend(unexpanded_delegated_types(app));
    // A `direct` helper's `route_for` that names no route stays a call
    // to a method nothing defines.
    out.extend(crate::lower::routes_to_library::direct::unresolved_route_for_calls(app).into_iter().map(|span| {
        Diagnostic::unsupported(
            span,
            None,
            "route_for",
            "in a `direct` helper, a name that is not a literal, or an interpolation spelling no named route that takes these arguments, so no target can call it",
        )
    }));
    out.extend(overridden_synthesized_accessors(app));
    // An attribute alias named in a query or an attribute read on a receiver its model isn't known for.
    out.extend(crate::lower::alias_attribute_keys::unresolved(app));
    out.extend(runtime_defined_surfaces(app));
    // Model class-body statements no pass lowers: their effect would be
    // dropped from the output, so each is an error, not an emit warning.
    let mut reported: crate::det::HashSet<crate::span::Span> =
        out.iter().filter(|d| d.severity == crate::diagnostic::Severity::Error).map(|d| d.span).collect();
    // Not by a synthetic span: unrelated calls share it.
    out.extend(
        crate::lower::model_to_library::unclaimed::diagnostics(app).into_iter().filter(|d| d.span.is_synthetic() || reported.insert(d.span)),
    );
    // A filter's return value is Rails' to discard (`around_action
    // :switch_locale` → `I18n.with_locale(locale, &action)`): nothing
    // escapes from its tail, so an `untyped` there is not a gradual
    // escape. Every other action's tail is its value.
    let filter_targets: crate::det::HashSet<Symbol> = app
        .controllers
        .iter()
        .flat_map(|c| c.body.iter())
        .filter_map(|item| match item {
            crate::dialect::ControllerBodyItem::Filter { filter, .. } => Some(filter.target.clone()),
            _ => None,
        })
        .chain(app.concern_filters.values().flatten().map(|f| f.target.clone()))
        .collect();
    for controller in &app.controllers {
        for action in controller.actions() {
            for default in action.opt_params.iter().map(|(_, d)| d).chain(action.kw_params.iter().filter_map(|(_, d)| d.as_ref())) {
                diagnose_expr(default, &mut out);
            }
            diagnose_expr_in(&action.body, &mut out, !filter_targets.contains(&action.name));
        }
        for method in controller.class_methods() {
            for default in method.params.iter().filter_map(|p| p.default.as_ref()) {
                diagnose_expr(default, &mut out);
            }
            diagnose_expr(&method.body, &mut out);
        }
    }
    for model in &app.models {
        for scope in model.scopes() {
            diagnose_expr(&scope.body, &mut out);
        }
        for method in model.methods() {
            diagnose_expr(&method.body, &mut out);
        }
    }
    for view in &app.views {
        diagnose_expr(&view.body, &mut out);
    }
    match &app.helper_diagnostics {
        Some(taken) => out.extend(taken.iter().cloned()),
        None => out.extend(diagnose_helper_modules(app)),
    }
    out.extend(app.unknown_association_targets.iter().cloned());
    out.extend(app.missing_attribute_writers.iter().cloned());
    // A pagy before 43's initializer settings pagy9.rb does not carry: the emitted app would paginate without them.
    if let Some(major) = crate::ingest::pagy_locked_major(app).filter(|m| *m < 9)
        && let Some(lock) = app.gem_lock.as_ref()
    {
        let version = lock.version_of("pagy").unwrap_or_default();
        out.push(Diagnostic::unsupported(
            crate::span::Span::synthetic(),
            None,
            "pagy",
            format!("pagy {version} (major {major}) is not modeled: only 9 (runtime pagy9.rb) and 43 (pagy.rb) are"),
        ));
    }
    if app.gem_lock.as_ref().is_some_and(|lock| lock.has("pagy")) && crate::ingest::pagy_locked_before_43(app) {
        for (span, what) in &app.pagy.unmodeled {
            out.push(Diagnostic::unsupported(*span, None, "pagy", format!("{what} is not modeled; the emitted app paginates without it")));
        }
    }
    out.extend(crate::lower::activerecord_import::refusals(app));
    out.extend(crate::ingest::delayed_job::refusals(app));
    out.extend(crate::ingest::audited::refusals(app));
    out.extend(app.gem_middleware_refusals.iter().cloned());
    out.extend(app.mail_hooks.refusals.iter().cloned());
    out.extend(app.included_hoist_conflicts.iter().cloned());
    out.extend(app.superclass_refusals.iter().cloned());
    cache_store_uses(app, &mut out);
    out.extend(app.current_attribute_refusals.iter().cloned());
    out.extend(app.gem_route_gaps.iter().cloned());
    out.extend(app.sitemap_gaps.iter().cloned());
    out.extend(app.paperclip_attachments.iter().cloned());
    out.extend(crate::lower::aws_s3::unmodeled(app));
    // after_initialize bodies are the app's own code run at boot
    // (`ingest::after_initialize`): checked like a model method, not under
    // the library policy, so a call with no runtime behind it is an error.
    if app.runs_after_initialize {
        for class in app.library_classes.iter().filter(|c| c.name.0.as_str() == crate::app::AFTER_INITIALIZE_RUNNER) {
            for method in class.methods() {
                diagnose_expr(&method.body, &mut out);
                // `run` is generated; only the callbacks carry the app's spans.
                if !method.name_span.is_synthetic() {
                    unchecked_callback_calls(&method.body, &mut out);
                }
            }
        }
    }
    for class in &app.library_classes {
        for initializer in class.ran.variables() {
            diagnose_expr(initializer, &mut out);
        }
    }
    if let Some(seeds) = &app.seeds {
        diagnose_expr(seeds, &mut out);
    }
    for stmt in &app.boot_program {
        diagnose_expr(stmt, &mut out);
    }
    unresolved_test_constants(app, &mut out);
    out
}

/// `ActiveSupport::Cache::Store` is a name to ask for (`is_a?`, `when`, a declared type): the runtime has none of what a
/// store inherits from Rails' (`read_entry` behind `fetch`), so inheriting it or building one is an error.
fn cache_store_uses(app: &App, out: &mut Vec<Diagnostic>) {
    const NAME: &str = "ActiveSupport::Cache::Store";
    for class in &app.library_classes {
        if class.parent.as_ref().is_some_and(|p| p.0.as_str().trim_start_matches("::") == NAME) {
            let detail = format!("`{}` inherits {NAME}, whose own methods the runtime does not have", class.name.0.as_str());
            out.push(Diagnostic::unsupported(class.parent_span, None, "superclass", detail));
        }
    }
    fn walk(e: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
            && !matches!(method.as_str(), "===" | "==" | "name" | "to_s")
            && matches!(&*recv.node, ExprNode::Const { path }
                if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["ActiveSupport", "Cache", "Store"]))
        {
            out.push(Diagnostic::unsupported(e.span, None, format!("{NAME}.{method}"), "the runtime has the class's name to ask for, not its own methods"));
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    crate::lower::for_each_emit_body_ref(app, &mut |body| walk(body, out));
}

/// A test that names a member of a Ruby core or standard-library
/// namespace that neither Ruby nor the app defines: `Digest::BLAKE3`,
/// which a gem adds to `Digest` and the app does not declare to
/// Roundhouse. The tests are emitted with the app, so the reference
/// reaches the emitted project, where nothing defines it: a strict
/// target's test build fails on it, and a Ruby one raises `NameError`.
/// It is the error the app's own code gets for the same constant.
///
/// Deliberately narrow. A test body's per-expression constant
/// diagnostics also fire on names that resolve another way: a class the
/// test declares inside its own body, a model an RSpec example reaches,
/// a test-framework class (`Rack::Test::UploadedFile`) the lowering
/// supplies, a core class the analyzer does not model (`TCPServer`). So
/// only a path whose first segment is a Ruby namespace, but which is not
/// itself a Ruby constant or a class of the app, is reported.
fn unresolved_test_constants(app: &App, out: &mut Vec<Diagnostic>) {
    use crate::ruby_core::CORE_CONSTANTS;
    let app_classes: Vec<&str> = app
        .models
        .iter()
        .map(|m| m.name.0.as_str())
        .chain(app.controllers.iter().map(|c| c.name.0.as_str()))
        .chain(app.library_classes.iter().map(|c| c.name.0.as_str()))
        .chain(app.test_modules.iter().flat_map(|t| t.inner_classes.iter().map(|c| c.name.0.as_str())))
        .collect();
    let reported = |path: &[Symbol]| -> bool {
        let segments: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
        let [first, _, ..] = segments.as_slice() else { return false };
        let name = segments.join("::");
        CORE_CONSTANTS.contains(first)
            && !CORE_CONSTANTS.contains(&name.as_str())
            && !app_classes.iter().any(|c| *c == name || c.ends_with(&format!("::{name}")))
    };
    fn walk(expr: &Expr, reported: &dyn Fn(&[Symbol]) -> bool, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Const { path } = &*expr.node
            && let Some(DiagnosticKind::Unsupported { construct, .. }) = &expr.diagnostic()
            && construct.as_str() == "constant"
        {
            if reported(path) {
                diagnose_expr(expr, out);
            }
            return;
        }
        expr.node.for_each_child(&mut |c| walk(c, reported, out));
    }
    for module in &app.test_modules {
        for test in &module.tests {
            walk(&test.body, &reported, out);
        }
        if let Some(setup) = &module.setup {
            walk(setup, &reported, out);
        }
        for helper in &module.helpers {
            walk(&helper.body, &reported, out);
        }
    }
}

/// [`diagnose`] plus the missing-preload coverage triple, for report
/// skins that state the denominator (#64: "0 findings" must be
/// distinguishable from "couldn't check").
pub fn diagnose_with_coverage(app: &App) -> (Vec<Diagnostic>, PreloadCoverage) {
    // The passes after the head read the app alone, as the head does, so they run beside it
    // and their findings follow the head's, in this order.
    let (mut out, (forwarding, (private_calls, filter_targets), (preload_diags, coverage))) = super::parallel::join(
        || diagnose_head(app),
        || {
            let (forwarding, (private_calls_and_filters, preload)) = super::parallel::join(
                || super::forwarding::diagnose(app),
                || {
                    super::parallel::join(
                        || (super::private_calls::diagnose(app), super::filter_targets::diagnose(app)),
                        // Static N+1 pass (#64): missing-preload warnings over the typed
                        // query chains, same-procedure and through the controller→view
                        // ivar channel.
                        || preload::missing_preload_report(app),
                    )
                },
            );
            (forwarding, private_calls_and_filters, preload)
        },
    );
    out.extend(forwarding);
    out.extend(private_calls);
    out.extend(filter_targets);
    out.extend(super::unresolved_mixins::diagnose(app));
    out.extend(preload_diags);
    unshipped_gem_helpers(app, &mut out);
    let refused_gem_sites: crate::det::HashSet<_> = out.iter().filter_map(|diagnostic| {
        matches!(&diagnostic.kind, DiagnosticKind::Unsupported { construct, .. }
            if construct.as_str() == "gem_requires_rails").then_some(diagnostic.span)
    }).collect();
    out.retain(|diagnostic| !matches!(&diagnostic.kind,
        DiagnosticKind::Unsupported { construct, .. }
            if construct.as_str() == "constant" && refused_gem_sites.contains(&diagnostic.span)
    ));

    // Collapse diagnostics that render to the same place with the same
    // text — same start position, same kind, same message. Method chains
    // whose links share a (not-yet-precise) start each emit there, so
    // `a.b`, `a.b.c`, `a.b.c.d` stack 2-5 squiggles of differing length
    // but identical tooltip on one spot. Key on `start` (what line:col
    // and the squiggle's anchor derive from), not the full range, so the
    // nested links collapse. `retain` keeps the first — and since the
    // walker emits the outer node before recursing, that's the longest,
    // outermost span. Self-correcting: once span preservation gives links
    // distinct starts, they survive on their own again.
    // Not left a warning: a call only an initializer's top-level `def` answers is a NameError in the emitted app.
    for d in &mut out {
        if let DiagnosticKind::UnresolvedType { expr_kind, name: Some(name) } = &d.kind
            && expr_kind.as_str() == "method call"
            && app.initializer_defs.contains(name)
        {
            *d = Diagnostic::unsupported(
                d.span,
                None,
                "method an initializer defines at top level",
                format!("`{}` is a method on Object only while the initializer has run, and the emitted app does not replay initializer code", name.as_str()),
            );
        }
    }
    let mut seen = crate::det::HashSet::default();
    out.retain(|d| seen.insert((d.span.file, d.span.start, d.code(), d.message.clone())));
    // A template no request reaches (`ingest::unreachable_views`): its errors stay visible, as warnings.
    if !app.unreachable_views.is_empty() {
        let files: crate::det::HashSet<crate::span::FileId> = app
            .views
            .iter()
            .filter(|v| app.unreachable_views.contains(&v.name))
            .flat_map(|v| std::iter::once(v.body.span.file).chain(v.variant_files()))
            .collect();
        for d in &mut out {
            if d.severity == crate::diagnostic::Severity::Error && files.contains(&d.span.file) {
                d.severity = crate::diagnostic::Severity::Warning;
            }
        }
    }
    super::attribution::explain_excluded_constants(&mut out, app);
    (out, coverage)
}

/// One warning per class that defines methods under computed names: the
/// sends the registry does not know there answer untyped
/// (`analyze::open_classes`), so what they return is not checked.
fn runtime_defined_surfaces(app: &App) -> Vec<Diagnostic> {
    let open = super::open_classes::OpenClasses::of(app);
    let mut out: Vec<Diagnostic> = open
        .classes()
        .map(|(class, class_side, span)| {
            let kind = DiagnosticKind::GradualUntyped { expr_kind: Symbol::new("runtime-defined method") };
            Diagnostic {
                span: *span,
                severity: crate::diagnostic::Severity::Warning,
                kind,
                message: format!(
                    "`{}` defines {} methods under names computed when it runs, so a call to one the source does not declare answers untyped",
                    class.0.as_str(),
                    if class_side { "class" } else { "instance" }
                ),
            }
        })
        .collect();
    out.sort_by_key(|d| (d.span.file.0, d.span.start, d.message.clone()));
    out
}

/// A model's own `def author` / `def author=` over an association's
/// accessor: Rails calls the model's, the model lowering keeps the
/// synthesized one (`push_user_methods`; a column's yields, and so does
/// the reader of one record), so the definition is reported rather than
/// dropped without a word.
fn overridden_synthesized_accessors(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for model in &app.models {
        let readers = crate::ingest::column_accessors::overridable_readers(model);
        let mut taken: crate::det::HashSet<String> = crate::det::HashSet::default();
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Association { assoc, .. } = item {
                taken.insert(assoc.name().as_str().to_string());
                taken.insert(format!("{}=", assoc.name().as_str()));
            }
        }
        for m in model.methods().filter(|m| {
            m.receiver == crate::dialect::MethodReceiver::Instance
                && matches!(m.kind, crate::dialect::AccessorKind::Method)
                && !m.name_span.is_synthetic()
        }) {
            if !taken.contains(m.name.as_str()) || (m.params.is_empty() && readers.contains(&m.name)) {
                continue;
            }
            out.push(Diagnostic::unsupported(
                m.name_span,
                None,
                "accessor override",
                format!(
                    "`{}#{}` overrides the accessor its association defines, and the emitted model keeps that accessor, so this definition does not run",
                    model.name.0.as_str(),
                    m.name.as_str()
                ),
            ));
        }
    }
    out
}

/// An `app/helpers` module runs in the view, so it is checked as one,
/// not under the library policy.
pub fn diagnose_helper_modules(app: &App) -> Vec<Diagnostic> {
    let helper_modules: crate::det::HashSet<&crate::ident::ClassId> = app.helper_method_index.values().chain(app.helper_modules.iter()).collect();
    let mut helper_out = Vec::new();
    for class in app.library_classes.iter().filter(|c| helper_modules.contains(&c.name)) {
        for method in class.methods() {
            for default in method.params.iter().filter_map(|p| p.default.as_ref()) {
                diagnose_expr(default, &mut helper_out);
            }
            diagnose_expr(&method.body, &mut helper_out);
        }
    }
    // Not an error: the ivar is the rendering view's, which the emitted helper reads as Rails does (only its type is unseeded)
    for d in &mut helper_out {
        if matches!(d.kind, DiagnosticKind::IvarUnresolved { .. }) {
            d.severity = crate::diagnostic::Severity::Warning;
        }
    }
    helper_out
}

/// A `<stem>_url` call that names no `protocol:` of its own, for a route whose `protocol:` would pick it
/// (`root to: …, protocol: …`): the emitted helper builds the request's protocol instead. A call naming its own
/// protocol, and every `_path`, take nothing from the option. Run at ingest (`ingest::app`), before the lowering
/// rewrites a `_url(host:)` call into a string.
pub(crate) fn route_protocol_urls(app: &App) -> Vec<Diagnostic> {
    if app.routes.url_protocols.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    crate::lower::for_each_emit_body_ref(app, &mut |body| {
        fn visit(e: &Expr, protocols: &[(String, crate::span::Span)], out: &mut Vec<Diagnostic>) {
            if let ExprNode::Send { recv, method, args, .. } = &*e.node
                && recv.as_ref().is_none_or(crate::lower::controller_to_library::rewrites::is_rails_url_helpers_chain)
                && let Some((stem, _)) = protocols.iter().find(|(stem, _)| method.as_str().strip_suffix("_url") == Some(stem.as_str()))
                && !args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { entries, .. }
                    if entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "protocol"))))
                && !e.span.is_synthetic()
            {
                out.push(Diagnostic::unsupported(
                    e.span,
                    None,
                    "route protocol",
                    format!("`{}` takes its protocol from the `{stem}` route's `protocol:`, which is not modeled; pass `protocol:` here", method.as_str()),
                ));
            }
            e.node.for_each_child(&mut |c| visit(c, protocols, out));
        }
        visit(body, &app.routes.url_protocols, &mut out);
    });
    out
}

/// A call in an `after_initialize` body that nothing checks: its receiver
/// is the gradual escape or untyped, or an implicit-self call is
/// unresolved. In a model method such a call is a warning; a carried
/// callback runs at boot with no caller to rescue it, so the callback is
/// carried only when every call resolves and this is an error. One report
/// per chain: `a.b.c` on an untyped `a` names `b`, the first unchecked link.
fn unchecked_callback_calls(expr: &Expr, out: &mut Vec<Diagnostic>) {
    fn unchecked(expr: &Expr) -> bool {
        match &*expr.node {
            ExprNode::Send { recv: Some(r), .. } => {
                matches!(r.ty, Some(Ty::Untyped)) || is_unknown_ty(r.ty.as_ref()) || open_framework_miss(r, expr)
            }
            ExprNode::Send { recv: None, .. } => is_unknown_ty(expr.ty.as_ref()),
            _ => false,
        }
    }
    // Typed on the receiver, yet unchecked: the open class answers a name it does not model untyped, and nothing runs it.
    fn open_framework_miss(recv: &Expr, call: &Expr) -> bool {
        matches!(&recv.ty, Some(Ty::Class { id, .. }) if crate::analyze::registry::stdlib::OPEN_FRAMEWORK_RECEIVERS.contains(&id.0.as_str()))
            && matches!(call.ty, Some(Ty::Untyped))
    }
    if let ExprNode::Send { recv, method, .. } = &*expr.node {
        let link_of_reported_chain = recv.as_ref().is_some_and(|r| unchecked(r));
        if unchecked(expr) && !link_of_reported_chain && expr.diagnostic().is_none() && !expr.span.is_synthetic() {
            let why = match recv.as_ref().map(|r| (r, &r.ty)) {
                Some((r, Some(Ty::Class { id, .. }))) if open_framework_miss(r, expr) => format!("`{}` does not model it", id.0.as_str()),
                _ => "it has no typed receiver".to_string(),
            };
            out.push(Diagnostic::unsupported(
                expr.span,
                None,
                "after_initialize callback call",
                format!("`{}`: {why}, so nothing checks that the emitted program answers it at boot", method.as_str()),
            ));
        }
    }
    expr.node.for_each_child(&mut |child| unchecked_callback_calls(child, out));
}

/// A type is "unknown" if it's `None` or `Ty::Var(n)` (a placeholder the
/// analyzer set for positions it couldn't resolve). `Ty::Untyped` —
/// the gradual escape — counts as *known*: the author signed that
/// position out of checking.
/// A request constraint the Ruby-family router asks (`lower::route_guards`) runs every request its
/// path matches, so a call in it on a value the analyzer cannot type (`request.env["warden"].send(…)`)
/// is an error there, not an unchecked send: answered at runtime, it would raise instead of refusing.
fn route_guard_untyped_sends(app: &App) -> Vec<Diagnostic> {
    // `placed`: the nearest enclosing span the source has; a desugared send (`h[k] += 1`) has none of its own.
    fn visit(expr: &Expr, placed: crate::span::Span, out: &mut Vec<Diagnostic>) {
        let placed = if expr.span.is_synthetic() { placed } else { expr.span };
        // The call's own type unknown too: a method the receiver's class does not answer (`format.json?`).
        // Not one every object answers (`params["id"].nil?`): that cannot raise, whatever the value is.
        if let ExprNode::Send { recv: Some(r), method, .. } = &*expr.node
            && !matches!(method.as_str(), "nil?" | "==" | "!=" | "!" | "equal?" | "is_a?" | "kind_of?" | "instance_of?" | "respond_to?" | "to_s" | "inspect" | "frozen?" | "hash" | "class")
            && (gradual(r.ty.as_ref()) || is_unknown_ty(r.ty.as_ref()) || is_unknown_ty(expr.ty.as_ref()))
            && expr.diagnostic().is_none()
        {
            out.push(Diagnostic::unsupported(
                placed,
                None,
                "request constraint",
                format!("`{method}` is called on a value the request constraint cannot type, so the router could not ask it"),
            ));
        }
        expr.node.for_each_child(&mut |child| visit(child, placed, out));
    }
    let mut out = Vec::new();
    for class in app.library_classes.iter().filter(|c| c.name.0.as_str() == crate::lower::route_guards::GUARD_CLASS) {
        for method in class.methods() {
            // One per constraint, its first such call: the rest follow from the same value.
            let mut found = Vec::new();
            visit(&method.body, method.body.span, &mut found);
            out.extend(found.into_iter().next());
        }
    }
    out
}

/// Not `Untyped` alone: a Hash read of an untyped value is `untyped | nil`, still nothing the router can check.
fn gradual(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Untyped) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| gradual(Some(v))),
        _ => false,
    }
}

pub(crate) fn is_unknown_ty(ty: Option<&Ty>) -> bool {
    match ty {
        None => true,
        Some(Ty::Var { .. }) => true,
        _ => false,
    }
}

fn unchecked_boot_calls(expr: &Expr, source: crate::span::Span, out: &mut Vec<Diagnostic>) {
    if let ExprNode::Send { recv, method, .. } = &*expr.node {
        let unchecked = match recv {
            Some(receiver) => is_unknown_ty(receiver.ty.as_ref()) || matches!(receiver.ty, Some(Ty::Untyped)),
            None => is_unknown_ty(expr.ty.as_ref()) || matches!(expr.ty, Some(Ty::Untyped)),
        };
        if unchecked && expr.diagnostic().is_none() {
            let span = if expr.span.file.0 == 0 { source } else { expr.span };
            out.push(Diagnostic::unsupported(
                span,
                None,
                "Puma boot callback call",
                format!("`{method}` in config/puma.rb has no resolved receiver or method"),
            ));
        }
    }
    expr.node.for_each_child(&mut |child| unchecked_boot_calls(child, source, out));
}

/// A send whose explicit receiver the analysis could not type.
pub struct UnknownReceiverSend {
    pub span: crate::span::Span,
    pub method: Symbol,
    /// The receiver is the gradual escape (`T.unsafe`, RBS `untyped`)
    /// rather than an unresolved type.
    pub gradual: bool,
    /// The receiver's type is known, but the send resolved to nothing on
    /// it: what `diagnose` reports as `send_dispatch_failed` in a model
    /// or controller body, and nothing reports elsewhere.
    pub known_receiver: bool,
}

/// Every send, in every emitted body, whose explicit receiver is
/// unknown or gradual, or known without the send resolving, and which
/// carries no diagnostic of its own.
///
/// Nothing checks such a send: no method table is consulted, so a
/// misspelled or unimplemented method passes. `diagnose` reports the
/// unresolved receiver only in model and controller bodies, and not at
/// all for a gradual one, so in a library class the send is silent. A
/// drop in errors that only moves sends here is a reclassification, not
/// progress; `check` prints the count beside the error total.
///
/// A receiver whose type names a class the registry does not hold
/// (`#: (Missing::AccessControl)`) is unknown, not known: there is no
/// method table to check it against.
/// True when `method` is registered on the receiver's class (either
/// side), walking parents and includes. A registered method that returns
/// `Ty::Var` still counts as resolved for the unknown-receiver ledger.
pub(crate) fn method_registered_on(
    classes: &HashMap<ClassId, ClassInfo>,
    ty: Option<&Ty>,
    method: &Symbol,
) -> bool {
    match ty {
        Some(Ty::Union { variants }) => {
            !variants.is_empty()
                && variants
                    .iter()
                    .all(|v| method_registered_on(classes, Some(v), method))
        }
        Some(Ty::Class { id, .. }) => {
            let mut current = Some(id);
            for _ in 0..32 {
                let Some(cid) = current else { break };
                let Some(class) = classes.get(cid) else { break };
                if class.instance_methods.contains_key(method)
                    || class.class_methods.contains_key(method)
                {
                    return true;
                }
                if class
                    .includes
                    .iter()
                    .any(|m| classes.get(m).is_some_and(|inc| {
                        inc.instance_methods.contains_key(method)
                            || inc.class_methods.contains_key(method)
                    }))
                {
                    return true;
                }
                current = class.parent.as_ref();
            }
            false
        }
        _ => false,
    }
}

pub fn unknown_receiver_sends(app: &App, classes: &HashMap<ClassId, ClassInfo>) -> Vec<UnknownReceiverSend> {
    fn visit(expr: &Expr, classes: &HashMap<ClassId, ClassInfo>, out: &mut Vec<UnknownReceiverSend>) {
        if let ExprNode::Send { recv: Some(r), method, .. } = &*expr.node {
            let gradual = matches!(r.ty, Some(Ty::Untyped));
            let unknown = is_unknown_ty(r.ty.as_ref())
                || matches!(&r.ty, Some(Ty::Class { id, .. }) if !classes.contains_key(id));
            // Dispatch evidence, not return shape: a known method that
            // answers `Ty::Var` is still checked.
            let known_receiver = !gradual
                && !unknown
                && is_unknown_ty(expr.ty.as_ref())
                && !method_registered_on(classes, r.ty.as_ref(), method);
            // `Ractor.make_shareable` and `Ractor.shareable_proc` the analysis read as written (`BodyTyper::ractor_written`).
            let ractor = matches!(&r.ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "Ractor");
            if (gradual || known_receiver || unknown)
                && !ractor
                && expr.diagnostic().is_none()
                && !expr.span.is_synthetic()
            {
                out.push(UnknownReceiverSend { span: expr.span, method: method.clone(), gradual, known_receiver });
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, classes, out));
    }
    let mut out = Vec::new();
    crate::lower::for_each_emit_body_ref(app, &mut |expr| visit(expr, classes, &mut out));
    let mut seen = crate::det::HashSet::default();
    out.retain(|s| seen.insert((s.span.file, s.span.start, s.span.end, s.method.clone())));
    out
}

/// Short label for what shape of expression resolved to `Untyped`.
/// Used for the `GradualUntyped` diagnostic message so a single
/// kind can name the syntactic position without each callsite
/// recomputing. Lowercase, grep-friendly.
fn expr_kind_label(expr: &Expr) -> &'static str {
    match &*expr.node {
        ExprNode::Send { .. } => "method call",
        ExprNode::Ivar { .. } => "ivar read",
        ExprNode::Var { .. } => "local read",
        ExprNode::Const { .. } => "constant read",
        ExprNode::Apply { .. } => "function call",
        ExprNode::Yield { .. } => "yield",
        _ => "expression",
    }
}

/// The identifier at an unresolved leaf position, for the
/// `UnresolvedType` message — the called method, read local, or
/// constant path. `None` for nameless positions (`yield`). An `Apply`
/// names its callee when that callee is itself a named leaf.
fn unresolved_name(expr: &Expr) -> Option<crate::ident::Symbol> {
    match &*expr.node {
        ExprNode::Send { method, .. } => Some(method.clone()),
        ExprNode::Var { name, .. } => Some(name.clone()),
        ExprNode::Const { path } => Some(crate::ident::Symbol::new(
            &path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
        )),
        ExprNode::Apply { fun, .. } => unresolved_name(fun),
        _ => None,
    }
}

fn regexp_call_refusal(expr: &Expr, out: &mut Vec<Diagnostic>) {
    if let Some(name) = crate::lower::string_core_ext::regexp_call_on_ruby_family_only(expr) {
        out.push(Diagnostic::unsupported(
            expr.span,
            Some(Symbol::from("strict targets")),
            format!("String#{name} with a Regexp"),
            "the Regexp form runs on the Ruby family's and Spinel's runtime only".to_string(),
        ));
    }
}

/// Whether `expr` alone reports an error.
pub(crate) fn has_errors(expr: &Expr) -> bool {
    let mut out = Vec::new();
    diagnose_expr(expr, &mut out);
    out.iter().any(|d| d.severity == crate::diagnostic::Severity::Error)
}

fn diagnose_expr(expr: &Expr, out: &mut Vec<Diagnostic>) {
    diagnose_expr_in(expr, out, true)
}

/// `value_used`: whether this expression's VALUE flows anywhere. A
/// statement before the end of a `Seq`, or the tail of a body whose
/// caller discards the result, contributes nothing downstream, so an
/// `untyped` there is not a gradual escape — reporting it counted the
/// same `I18n.with_locale` twice (the call, then the body `Seq` that
/// takes its tail's type) and once more for nothing. Every other
/// diagnostic is position-independent and reported regardless.
fn core_value_lacks(ty: &Ty, method: &str) -> bool {
    let class = match ty {
        Ty::Str => "String",
        Ty::Int => "Integer",
        Ty::Float => "Float",
        Ty::Sym => "Symbol",
        Ty::Array { .. } => "Array",
        Ty::Hash { .. } => "Hash",
        _ => return false,
    };
    !crate::ruby_core::instance_methods::object_answers(method)
        && !crate::ruby_core::instance_methods::core_value_definers(method).contains(&class)
}

fn diagnose_expr_in(expr: &Expr, out: &mut Vec<Diagnostic>, value_used: bool) {
    // Diagnostic annotations set by the body-typer during analyze.
    // These are the IR-carried path: detection happens once at the
    // point of typing, and every reader (including this walker) sees
    // the same set.
    if let Some(kind) = &expr.diagnostic() {
        let message = match kind {
            // Types render as a Ruby developer reads them (`Integer?`,
            // `Product`), not as the IR's Debug form — the message is
            // what the editor, the MCP and `check` show.
            DiagnosticKind::IncompatibleBinop { op, lhs_ty, rhs_ty } => {
                format!(
                    "`{}` with incompatible operand types: {} {} {}",
                    op.as_str(),
                    render_ty(lhs_ty),
                    op.as_str(),
                    render_ty(rhs_ty)
                )
            }
            DiagnosticKind::IvarUnresolved { name } => {
                format!("@{} has no known type", name.as_str())
            }
            DiagnosticKind::SendDispatchFailed { method, recv_ty } => {
                format!("no known method `{}` on {}", method.as_str(), render_ty(recv_ty))
            }
            DiagnosticKind::GradualUntyped { expr_kind } => {
                format!("{} resolves to RBS `untyped` (gradual escape)", expr_kind.as_str())
            }
            DiagnosticKind::UnresolvedType { expr_kind, name } => {
                Diagnostic::unresolved_type_text(expr_kind, name.as_ref())
            }
            DiagnosticKind::Unsupported { target, construct, detail } => {
                let mut m = Diagnostic::unsupported_text(target.as_ref(), construct);
                if !detail.is_empty() {
                    m.push_str(": ");
                    m.push_str(detail);
                }
                m
            }
            // Parse diagnostics come from the ingest parse wrapper and
            // MissingPreload from the post-walk preload pass — neither
            // is carried as an `Expr.diagnostic` annotation; handled
            // defensively so the match stays exhaustive.
            DiagnosticKind::Parse { message } => format!("syntax error: {message}"),
            DiagnosticKind::MissingPreload { association, .. } => {
                format!("query does not preload :{}", association.as_str())
            }
            // From `App::ingest_drops`, never an `Expr.diagnostic`.
            DiagnosticKind::IngestUnsupported { .. } => Diagnostic::stub_text(kind),
            // Produced by `lower::apply_post_analyze_lowerings` as
            // returned lists, never as `Expr.diagnostic` annotations;
            // handled defensively so the match stays exhaustive.
            DiagnosticKind::BlankUnlowered { method, reason, .. } => {
                format!("`{}` left as dynamic dispatch ({})", method.as_str(), reason.as_str())
            }
            DiagnosticKind::LowerResidue { pass, construct, reason } => {
                format!(
                    "`{}` left unlowered by {} ({})",
                    construct.as_str(),
                    pass.as_str(),
                    reason.as_str()
                )
            }
            // Produced by `filter_targets::diagnose` as a returned list,
            // never as an `Expr.diagnostic` annotation.
            DiagnosticKind::UndefinedFilterTarget { .. } => Diagnostic::stub_text(kind),
            // Produced by `graphql::diagnose` as a returned list.
            DiagnosticKind::GraphqlNullableField { .. } => Diagnostic::stub_text(kind),
            // Produced by `ingest::initializer_ledger` as a returned list.
            DiagnosticKind::UnconsumedInitializer { .. } => Diagnostic::stub_text(kind),
            // Produced by `ingest::model::validations` as a pushed note.
            DiagnosticKind::IgnoredValidatorOption { .. } => Diagnostic::stub_text(kind),
        };
        if !matches!(
            kind,
            DiagnosticKind::Unsupported { construct, .. }
                if construct.as_str() == crate::diagnostic::CONSTRUCTOR_KEYWORD_ARGUMENTS
        ) {
            let severity = match kind {
                // Not an error where some operand arm takes it: Ruby raises for the others, which the ruby family runs as written and a strict target reports or checks (`lower::nil_operand`)
                DiagnosticKind::IncompatibleBinop { op, lhs_ty, rhs_ty }
                    if crate::analyze::body::some_operands_take_it(op.as_str(), lhs_ty, rhs_ty)
                        // Not with a nil operand, which the receiver's own operator does not take either.
                        || (matches!(&*expr.node, ExprNode::Send { recv: Some(r), .. } if r.decisions & crate::expr::NILABLE_OPERATOR_RECEIVER != 0)
                            && !matches!(rhs_ty, Ty::Nil)) =>
                {
                    crate::diagnostic::Severity::Warning
                }
                DiagnosticKind::Unsupported { .. } if expr.decisions & crate::expr::UNCALLED_DEFINER != 0 => crate::diagnostic::Severity::Warning,
                _ => Diagnostic::default_severity(kind),
            };
            out.push(Diagnostic { span: expr.span, kind: kind.clone(), severity, message });
        }
    }

    // RBS-declared `untyped` reaches this site. Emit a GradualUntyped
    // warning so consumers can track gradual-escape coverage and so
    // strict-target emitters can elevate to Error at emit time. The
    // body-typer doesn't annotate `expr.diagnostic` for Untyped — the
    // walker is the natural place since every node's `.ty` already
    // carries the signal.
    // A `Seq` has its tail's type; the tail reports itself. ForwardArgs is
    // an argument-packet marker, not a value escaping the type system.
    if value_used
        && matches!(expr.ty.as_ref(), Some(Ty::Untyped))
        && !matches!(
            &*expr.node,
            ExprNode::Seq { .. } | ExprNode::ForwardArgs | ExprNode::ForwardKeywords
                | ExprNode::ForwardKeywordsWithPairs { .. }
        )
    {
        let kind = DiagnosticKind::GradualUntyped {
            expr_kind: crate::ident::Symbol::new(expr_kind_label(expr)),
        };
        out.push(Diagnostic {
            span: expr.span,
            severity: Diagnostic::default_severity(&kind),
            kind,
            message: format!(
                "{} resolves to RBS `untyped` (gradual escape)",
                expr_kind_label(expr)
            ),
        });
    }

    if expr.decisions & crate::expr::SINGLETON_NAME_ERROR != 0 {
        out.push(crate::lower::residue_diagnostic(
            "singleton_constant",
            "constant",
            expr.span,
            "ruby_name_error",
            "a bare constant in `class << self` that only the class's ancestors define: Ruby raises NameError there, and so does this".to_string(),
        ));
    }
    if expr.decisions & crate::expr::GUARDED_NAME_ERROR != 0 {
        out.push(crate::lower::residue_diagnostic(
            "guarded_constant",
            "constant",
            expr.span,
            "ruby_name_error",
            "a constant that no gem of the app, Ruby or the app defines where this read looks for it: Ruby raises NameError there, and so does this".to_string(),
        ));
    }
    match &*expr.node {
        ExprNode::Ivar { name } => {
            // Not a generated reader's: an `attr_reader` left as written is not reported either.
            if is_unknown_ty(expr.ty.as_ref()) && !expr.span.is_synthetic() {
                let kind = DiagnosticKind::IvarUnresolved { name: name.clone() };
                out.push(Diagnostic {
                    span: expr.span,
                    severity: Diagnostic::default_severity(&kind),
                    kind,
                    message: format!("@{} has no known type", name.as_str()),
                });
            }
        }
        ExprNode::Send { recv: Some(r), method, .. } => {
            regexp_call_refusal(expr, out);
            // A resolved content-type writer can answer an unresolved RHS.
            // Its result warning is already carried by the typer; it is not
            // evidence that the receiver lacks the writer.
            let unresolved_assignment = method.as_str() == "content_type="
                && matches!(expr.diagnostic(), Some(DiagnosticKind::UnresolvedType { expr_kind, .. })
                    if expr_kind.as_str() == "assignment result");
            // Not every untyped send: one a lowering built after analysis carries no type at all (`None`), and reading that
            // as a failed dispatch reported `String#to_s` at emit, never at check; only a core value missing the method is.
            let failed = match &expr.ty {
                Some(Ty::Var { .. }) => true,
                None => r.ty.as_ref().is_some_and(|t| core_value_lacks(t, method.as_str())),
                _ => false,
            };
            if !is_unknown_ty(r.ty.as_ref()) && failed && !unresolved_assignment {
                let recv_ty = r.ty.clone().unwrap_or_else(|| Ty::Var { var: crate::ident::TyVar(0) });
                let kind = DiagnosticKind::SendDispatchFailed {
                    method: method.clone(),
                    recv_ty: recv_ty.clone(),
                };
                out.push(Diagnostic {
                    span: expr.span,
                    severity: Diagnostic::default_severity(&kind),
                    kind,
                    message: format!(
                        "no known method `{}` on {}",
                        method.as_str(),
                        render_ty(&recv_ty),
                    ),
                });
            }
        }
        _ => {}
    }

    // Residual unresolved positions the specific checks above don't
    // cover — the "silently unresolved" set. The body-typer left these
    // as an open inference variable (`Ty::Var`) or never stamped a type
    // (`None`), but no diagnostic fires today, so they pass invisibly:
    //   - implicit-self sends (`controller_name`, recv: None)
    //   - bare local and constant reads
    //   - function applies and yields
    // Ivars are reported by IvarUnresolved; explicit-receiver sends with
    // a *known* receiver by SendDispatchFailed. An explicit receiver that
    // is itself unresolved is reported on the receiver node when we
    // recurse, so the outer send is skipped here to avoid double-counting
    // the same root cause.
    //
    // A node the compiler synthesized (an `attr_writer`'s `value`) has no
    // source position: there is nothing for the author to look at or fix.
    if is_unknown_ty(expr.ty.as_ref()) && !expr.span.is_synthetic()
        && !matches!(expr.diagnostic(), Some(DiagnosticKind::Unsupported { .. }))
    {
        let report = matches!(
            &*expr.node,
            ExprNode::Send { recv: None, .. }
                | ExprNode::Var { .. }
                | ExprNode::Const { .. }
                | ExprNode::Apply { .. }
                | ExprNode::Yield { .. }
        );
        if report {
            let label = crate::ident::Symbol::new(expr_kind_label(expr));
            let name = unresolved_name(expr);
            let message = Diagnostic::unresolved_type_text(&label, name.as_ref());
            let kind = DiagnosticKind::UnresolvedType { expr_kind: label, name };
            out.push(Diagnostic {
                span: expr.span,
                severity: Diagnostic::default_severity(&kind),
                kind,
                message,
            });
        }
    }

    // Recurse into children so we surface every unresolved position.
    match &*expr.node {
        ExprNode::Send { recv, args, block, .. } => {
            if let Some(r) = recv {
                diagnose_expr(r, out);
            }
            for a in args {
                diagnose_expr(a, out);
            }
            if let Some(b) = block {
                diagnose_expr(b, out);
            }
        }
        ExprNode::Seq { exprs } => {
            let last = exprs.len().saturating_sub(1);
            for (i, e) in exprs.iter().enumerate() {
                diagnose_expr_in(e, out, value_used && i == last);
            }
        }
        ExprNode::Array { elements: exprs, .. } => {
            for e in exprs {
                diagnose_expr(e, out);
            }
        }
        ExprNode::Hash { entries, .. } => {
            for (k, v) in entries {
                diagnose_expr(k, out);
                diagnose_expr(v, out);
            }
        }
        ExprNode::StringInterp { parts } => {
            for p in parts {
                if let crate::expr::InterpPart::Expr { expr } = p {
                    diagnose_expr(expr, out);
                }
            }
        }
        ExprNode::BoolOp { left, right, .. }
        | ExprNode::RescueModifier { expr: left, fallback: right } => {
            diagnose_expr(left, out);
            diagnose_expr(right, out);
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            diagnose_expr(cond, out);
            diagnose_expr(then_branch, out);
            diagnose_expr(else_branch, out);
        }
        ExprNode::Case { scrutinee, arms } => {
            diagnose_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    diagnose_expr(g, out);
                }
                diagnose_expr(&arm.body, out);
            }
        }
        ExprNode::CaseMatch { scrutinee, arms, else_body } => {
            diagnose_expr(scrutinee, out);
            for arm in arms {
                arm.pattern.for_each_expr(&mut |e| diagnose_expr(e, out));
                if let Some((_, g)) = &arm.guard {
                    diagnose_expr(g, out);
                }
                diagnose_expr(&arm.body, out);
            }
            if let Some(e) = else_body {
                diagnose_expr(e, out);
            }
        }
        ExprNode::MatchPredicate { value, pattern } | ExprNode::MatchRequired { value, pattern } => {
            diagnose_expr(value, out);
            pattern.for_each_expr(&mut |e| diagnose_expr(e, out));
        }
        ExprNode::Let { value, body, .. } => {
            diagnose_expr(value, out);
            diagnose_expr(body, out);
        }
        ExprNode::Lambda { body, .. } => {
            diagnose_expr(body, out);
        }
        ExprNode::MethodRef { recv, .. } => {
            if let Some(r) = recv {
                diagnose_expr(r, out);
            }
        }
        ExprNode::Apply { fun, args, block } => {
            diagnose_expr(fun, out);
            for a in args {
                diagnose_expr(a, out);
            }
            if let Some(b) = block {
                diagnose_expr(b, out);
            }
        }
        ExprNode::Assign { target, value }
        | ExprNode::OpAssign { target, value, .. } => {
            diagnose_expr(value, out);
            if let LValue::Attr { recv, .. } = target {
                diagnose_expr(recv, out);
            }
            if let LValue::Index { recv, index } = target {
                diagnose_expr(recv, out);
                diagnose_expr(index, out);
            }
        }
        ExprNode::Yield { args } => {
            for a in args {
                diagnose_expr(a, out);
            }
        }
        ExprNode::Raise { value } => diagnose_expr(value, out),
        ExprNode::Return { value } => diagnose_expr(value, out),
        ExprNode::Super { args, block } => {
            if let Some(args) = args {
                for a in args {
                    diagnose_expr(a, out);
                }
            }
            if let Some(b) = block {
                diagnose_expr(b, out);
            }
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            diagnose_expr(body, out);
            for rc in rescues {
                for c in &rc.classes {
                    diagnose_expr(c, out);
                }
                diagnose_expr(&rc.body, out);
            }
            if let Some(e) = else_branch {
                diagnose_expr(e, out);
            }
            if let Some(e) = ensure {
                diagnose_expr(e, out);
            }
        }
        ExprNode::Next { value } | ExprNode::Break { value } => {
            if let Some(v) = value { diagnose_expr(v, out); }
        }
        ExprNode::Splat { value } | ExprNode::KeywordSplat { value } => diagnose_expr(value, out),
        ExprNode::ForwardKeywordsWithPairs { entries } => {
            for (key, value) in entries {
                diagnose_expr(key, out);
                diagnose_expr(value, out);
            }
        }
        ExprNode::MultiAssign { targets, value } => {
            diagnose_expr(value, out);
            for target in targets {
                if let LValue::Attr { recv, .. } = target {
                    diagnose_expr(recv, out);
                }
                if let LValue::Index { recv, index } = target {
                    diagnose_expr(recv, out);
                    diagnose_expr(index, out);
                }
            }
        }
        ExprNode::While { cond, body, .. } => {
            diagnose_expr(cond, out);
            diagnose_expr(body, out);
        }
        ExprNode::Range { begin, end, .. } => {
            if let Some(b) = begin { diagnose_expr(b, out); }
            if let Some(e) = end { diagnose_expr(e, out); }
        }
        ExprNode::Cast { value, .. } => diagnose_expr(value, out),
        ExprNode::Lit { .. }
        | ExprNode::Var { .. }
        | ExprNode::Ivar { .. }
        | ExprNode::Const { .. }
        | ExprNode::Retry
        | ExprNode::Redo
        | ExprNode::ForwardArgs
        | ExprNode::ForwardKeywords
        | ExprNode::Defined { .. }
        | ExprNode::SelfRef => {}
    }
}

/// A write through the class's own writer in a load-time conditional whose
/// branch is not settled at compile time: the emitted conditional selects
/// methods only, so the write would run in no branch.
fn unsettled_conditional_writes(app: &App) -> Vec<Diagnostic> {
    fn writes<'a>(conditional: &'a crate::dialect::ConditionalDefinitions, out: &mut Vec<&'a Expr>) {
        for arm in &conditional.arms {
            // Not a branch's `include` / `require` / visibility marker: the emitted conditional writes those in it.
            out.extend(arm.statements.iter().filter(|st| !matches!(&*st.node,
                ExprNode::Send { recv: None, method, .. } if matches!(method.as_str(), "include" | "require" | "private" | "public" | "protected"))));
            for nested in &arm.nested {
                writes(nested, out);
            }
        }
    }
    let mut out = Vec::new();
    for lc in &app.library_classes {
        for conditional in &lc.conditional_definitions {
            let mut found = Vec::new();
            writes(conditional, &mut found);
            for write in found {
                out.push(Diagnostic::unsupported(
                    write.span,
                    None,
                    "load-time conditional",
                    "a class setting written in a load-time conditional whose branch is not known when compiling is not modeled".to_string(),
                ));
            }
        }
    }
    out
}

/// A class or module declared in a load-time conditional that another
/// support file also declares, unconditionally. The IR holds one class
/// per name, so the two bodies merge and the emitted tree writes the
/// merged class inside the conditional's branch: when the branch does
/// not run, what the other file defines is missing too, where Ruby still
/// defines it. Reported at the conditional declaration, naming the other
/// file. A reopening in the same file is not detected here.
fn conditional_declarations_reopened(app: &App) -> Vec<Diagnostic> {
    fn declarations(conditional: &crate::dialect::ConditionalDefinitions, out: &mut Vec<(crate::ident::ClassId, u32)>) {
        for arm in &conditional.arms {
            out.extend(arm.declarations.iter().map(|d| (d.name.clone(), d.start)));
            for nested in &arm.nested {
                declarations(nested, out);
            }
        }
    }
    let source_of = |file: crate::span::FileId| -> Option<&str> {
        app.sources.get((file.0 as usize).checked_sub(1)?).map(|s| s.path.as_str())
    };
    let relative = |path: &str| -> String {
        path.strip_prefix(app.root.as_str()).map(|p| p.trim_start_matches('/')).unwrap_or(path).to_string()
    };
    let mut out = Vec::new();
    for lc in &app.library_classes {
        for conditional in &lc.conditional_definitions {
            let Some(own) = source_of(conditional.span.file) else { continue };
            let mut declared = Vec::new();
            declarations(conditional, &mut declared);
            for (name, start) in declared {
                let others: Vec<String> = app
                    .library_class_files
                    .iter()
                    .filter(|(source, names)| source != own && names.contains(&name))
                    .map(|(source, _)| relative(source))
                    .collect();
                if others.is_empty() {
                    continue;
                }
                let span = crate::span::Span { file: conditional.span.file, start, end: start + 1 };
                out.push(Diagnostic::unsupported(
                    span,
                    None,
                    "conditional declaration reopened elsewhere",
                    format!(
                        "`{}` is declared in a load-time conditional here and unconditionally in {}; the emitted tree writes the merged class inside the conditional's branch, so when the branch does not run what {} defines is missing as well, which is not modeled",
                        name.0.as_str(),
                        others.join(", "),
                        if others.len() == 1 { "that file" } else { "those files" },
                    ),
                ));
            }
        }
    }
    out
}
