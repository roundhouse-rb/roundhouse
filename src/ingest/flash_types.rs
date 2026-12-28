//! `add_flash_types :error` as a private reader and `redirect_to(…, flash: { error: … })`: the runtime's redirect takes no open keywords.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::dialect::{Controller, ControllerBodyItem};
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

const BUILT_IN: &[&str] = &["alert", "notice"];

const RENDER_OPTIONS: &[&str] = &[
    "action", "as", "assigns", "body", "callback", "collection", "content_type", "file", "formats", "handlers", "html", "inline",
    "js", "json", "layout", "locals", "location", "object", "partial", "plain", "prefixes", "renderable", "status", "template",
    "text", "turbo_stream", "variants", "xml",
];

const OPTION: &str = "flash type option";

const REDIRECTS: &[&str] = &["redirect_to", "redirect_back", "redirect_back_or_to"];

/// Not a String type: Rails compares it with the options' keys, so it takes no `error:`.
fn literal_types(expr: &Expr) -> Option<Vec<Symbol>> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "add_flash_types" {
        return None;
    }
    let mut types = Vec::new();
    for arg in args {
        let named = match &*arg.node {
            ExprNode::Splat { value } => value,
            _ => arg,
        };
        types.extend(super::controller_macro_synth::expr_symbol_list(named)?);
    }
    Some(types)
}

fn is_macro(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "add_flash_types")
}

pub(super) fn carry_included_block_types(app: &mut App) {
    use crate::dialect::ModelBodyItem;
    let declared: HashMap<ClassId, Vec<Expr>> = app
        .concern_model_items
        .iter()
        .filter_map(|(module, items)| {
            let calls: Vec<Expr> = items
                .iter()
                .filter_map(|item| match item {
                    ModelBodyItem::Unknown { expr, .. } if is_macro(expr) => Some(expr.clone()),
                    _ => None,
                })
                .collect();
            (!calls.is_empty()).then(|| (module.clone(), calls))
        })
        .collect();
    if declared.is_empty() {
        return;
    }
    // Rails runs the `included` block of a concern's own concerns first.
    fn gather(module: &ClassId, declared: &HashMap<ClassId, Vec<Expr>>, includes: &HashMap<ClassId, Vec<ClassId>>, seen: &mut HashSet<ClassId>, out: &mut Vec<Expr>) {
        if !seen.insert(module.clone()) {
            return;
        }
        includes.get(module).into_iter().flatten().for_each(|inner| gather(inner, declared, includes, seen, out));
        out.extend(declared.get(module).into_iter().flatten().cloned());
    }
    let includes: HashMap<ClassId, Vec<ClassId>> =
        app.library_classes.iter().filter(|c| c.is_module).map(|c| (c.name.clone(), c.cloned_includes())).collect();
    for controller in &mut app.controllers {
        let mut at = 0;
        while at < controller.body.len() {
            let mut calls = Vec::new();
            if let ControllerBodyItem::Unknown { expr, .. } = &controller.body[at]
                && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                && method.as_str() == "include"
            {
                for arg in args.iter().rev() {
                    if let ExprNode::Const { path } = &*arg.node {
                        gather(&crate::analyze::mixin_path_id(path), &declared, &includes, &mut HashSet::default(), &mut calls);
                    }
                }
            }
            for expr in calls {
                at += 1;
                controller.body.insert(at, ControllerBodyItem::Unknown { expr, leading_comments: Vec::new(), leading_blank_line: false });
            }
            at += 1;
        }
    }
}

fn lineage<'a>(by_name: &HashMap<&str, &'a Controller>, controller: &'a Controller) -> Vec<&'a Controller> {
    let mut chain = vec![controller];
    while let Some(parent) = chain[chain.len() - 1].parent.as_ref().and_then(|p| by_name.get(p.0.as_str().trim_start_matches("::"))) {
        if chain.len() > by_name.len() {
            break;
        }
        chain.push(parent);
    }
    chain
}

/// Not every controller: Rails raises NoMethodError on the macro in an `ActionController::API` one without the module.
fn has_flash(chain: &[&Controller]) -> bool {
    let includes = chain.iter().flat_map(|c| &c.body).any(|item| {
        matches!(item, ControllerBodyItem::Unknown { expr, .. } if matches!(&*expr.node, ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "include" && args.iter().any(|a| matches!(&*a.node, ExprNode::Const { path }
                if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["ActionController", "Flash"])))))
    });
    let root = chain[chain.len() - 1].parent.as_ref().map(|p| p.0.as_str().trim_start_matches("::"));
    includes || root != Some("ActionController::API")
}

pub(super) fn expands(app: &App, controller: &Controller, expr: &Expr) -> bool {
    if literal_types(expr).is_none() {
        return false;
    }
    let by_name = app.controllers.iter().map(|c| (c.name.0.as_str(), c)).collect();
    has_flash(&lineage(&by_name, controller))
}

pub(super) fn lower_flash_types(app: &mut App) {
    if !app.controllers.iter().any(|c| c.body.iter().any(|i| matches!(i, ControllerBodyItem::Unknown { expr, .. } if is_macro(expr)))) {
        return;
    }
    let by_name: HashMap<&str, &Controller> = app.controllers.iter().map(|c| (c.name.0.as_str(), c)).collect();
    let declared = |c: &Controller| -> Vec<(Symbol, crate::span::Span)> {
        c.body
            .iter()
            .filter_map(|item| match item {
                ControllerBodyItem::Unknown { expr, .. } => literal_types(expr).map(|types| (types, expr.span)),
                _ => None,
            })
            .flat_map(|(types, span)| types.into_iter().map(move |t| (t, span)))
            .filter(|(t, _)| !BUILT_IN.contains(&t.as_str()))
            .collect()
    };
    struct Plan {
        readers: Vec<(Symbol, crate::span::Span)>,
        takes: HashSet<Symbol>,
        subclass_only: HashSet<Symbol>,
    }
    let mut plans: Vec<Plan> = Vec::new();
    let mut below: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    for controller in &app.controllers {
        let chain = lineage(&by_name, controller);
        if !has_flash(&chain) {
            plans.push(Plan { readers: Vec::new(), takes: HashSet::default(), subclass_only: HashSet::default() });
            continue;
        }
        let inherited: HashSet<Symbol> = chain[1..].iter().flat_map(|c| declared(c)).map(|(t, _)| t).collect();
        let mut readers: Vec<(Symbol, crate::span::Span)> = Vec::new();
        for (t, span) in declared(controller) {
            if !inherited.contains(&t) && !readers.iter().any(|(r, _)| *r == t) {
                readers.push((t, span));
            }
        }
        for ancestor in &chain[1..] {
            below.entry(ancestor.name.clone()).or_default().extend(readers.iter().map(|(t, _)| t.clone()));
        }
        let takes = inherited.into_iter().chain(readers.iter().map(|(t, _)| t.clone())).collect();
        plans.push(Plan { readers, takes, subclass_only: HashSet::default() });
    }
    for (controller, plan) in app.controllers.iter().zip(&mut plans) {
        if let Some(types) = below.remove(&controller.name) {
            plan.subclass_only = types.into_iter().filter(|t| !plan.takes.contains(t)).collect();
        }
    }
    for (at, plan) in plans.into_iter().enumerate() {
        for item in &mut app.controllers[at].body {
            match item {
                ControllerBodyItem::Unknown { expr, .. } if is_macro(expr) => {}
                ControllerBodyItem::Unknown { expr, .. } => rewrite_redirects(expr, &plan.takes, &plan.subclass_only),
                ControllerBodyItem::Action { action, .. } => rewrite_redirects(&mut action.body, &plan.takes, &plan.subclass_only),
                _ => {}
            }
        }
        define_readers(app, at, &plan.readers);
    }
}

fn define_readers(app: &mut App, at: usize, readers: &[(Symbol, crate::span::Span)]) {
    let class = app.controllers[at].name.clone();
    let mut src = String::new();
    let mut exposed = Vec::new();
    for (name, macro_span) in readers {
        let from_concern = app.in_included_block(&class, *macro_span);
        let own = app.controllers[at].body.iter().position(|i| matches!(i, ControllerBodyItem::Action { action, .. } if action.name == *name));
        exposed.push(name.clone());
        if let Some(own) = own {
            let ControllerBodyItem::Action { action, .. } = &app.controllers[at].body[own] else { continue };
            // The macro is a `define_method`: a `def` that runs later replaces it, and one before it is replaced.
            let declared_at = app.controllers[at]
                .body
                .iter()
                .position(|i| matches!(i, ControllerBodyItem::Unknown { expr, .. } if expr.span == *macro_span && is_macro(expr)));
            let later = if action.name_span.file == macro_span.file {
                action.name_span.start > macro_span.start
            } else {
                from_concern && declared_at.is_none_or(|declared| own > declared)
            };
            if later {
                continue;
            }
            app.controllers[at].body.remove(own);
        }
        src.push_str(&format!("  def {name}\n    flash[:{name}]\n  end\n\n", name = name.as_str()));
    }
    if exposed.is_empty() {
        return;
    }
    super::controller_macro_synth::append_private_actions(&mut app.controllers[at], "<add_flash_types>", &src);
    app.declare_helper_methods(exposed, &[class]);
}

fn refuse(expr: &mut Expr, detail: String) {
    expr.set_diagnostic(Some(DiagnosticKind::Unsupported { target: None, construct: Symbol::from(OPTION), detail }));
}

/// Not left to the diagnostics' own walk, which reads method bodies and no class-body call or block.
pub(crate) fn diagnose(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for item in app.controllers.iter().flat_map(|c| &c.body) {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        if is_macro(expr) && literal_types(expr).is_none() {
            out.push(Diagnostic::unsupported(expr.span, None, "add_flash_types", "a flash type that is not a literal Symbol is not read"));
        }
        refused_options(expr, &mut out);
    }
    out
}

fn refused_options(e: &Expr, out: &mut Vec<Diagnostic>) {
    if let Some(DiagnosticKind::Unsupported { construct, detail, .. }) = e.diagnostic()
        && construct.as_str() == OPTION
    {
        out.push(Diagnostic::unsupported(e.span, None, OPTION, detail.clone()));
    }
    e.node.for_each_child(&mut |c| refused_options(c, out));
}

fn is_pure(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_pure),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_pure(k) && is_pure(v)),
        _ => false,
    }
}

// Not a variable, which code between its read and its use may set.
fn is_constant(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_constant),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_constant(k) && is_constant(v)),
        _ => false,
    }
}

fn is_truthy(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { value } => !matches!(value, Literal::Nil | Literal::Bool { value: false }),
        ExprNode::StringInterp { .. } | ExprNode::Array { .. } | ExprNode::Hash { .. } => true,
        _ => false,
    }
}

fn rewrite_redirects(e: &mut Expr, takes: &HashSet<Symbol>, subclass_only: &HashSet<Symbol>) {
    e.node.for_each_child_mut(&mut |c| rewrite_redirects(c, takes, subclass_only));
    let span = e.span;
    let ExprNode::Send { recv, method, args, .. } = &mut *e.node else { return };
    // Rails' `render` writes no flash: it ignores the option, which the Spinel tree's takes no keyword for.
    if recv.is_none()
        && method.as_str() == "render"
        && let Some(last) = args.last_mut()
        && let ExprNode::Hash { entries, .. } = &mut *last.node
    {
        entries.retain(|(k, v)| {
            !(is_pure(v)
                && matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                    if takes.contains(value) && !RENDER_OPTIONS.contains(&value.as_str())))
        });
        if entries.is_empty() {
            args.pop();
        }
        return;
    }
    if !recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) || !REDIRECTS.contains(&method.as_str()) {
        return;
    }
    // Not `redirect_to`'s first argument: there the keys are the URL's.
    if method.as_str() != "redirect_back" && args.len() < 2 {
        return;
    }
    let method = method.clone();
    let Some(options) = args.last_mut() else { return };
    let ExprNode::Hash { entries, kwargs } = &mut *options.node else { return };
    let key = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    };
    let undecided = entries.iter().find_map(|(k, _)| key(k).filter(|k| subclass_only.contains(k)));
    if let Some(name) = undecided {
        let detail = format!("`{}:` in `{}` is a flash type only a subclass of this controller declares", name.as_str(), method.as_str());
        refuse(e, detail);
        return;
    }
    let typed = |k: &Expr| key(k).is_some_and(|k| takes.contains(&k));
    let Some(first) = entries.iter().position(|(k, _)| typed(k)) else { return };
    let moved = |k: &Expr| typed(k) || key(k).is_some_and(|k| k.as_str() == "flash");
    // Not moved past a value that runs code: the typed options end up together, where the first of them stood.
    let last = entries.iter().rposition(|(k, _)| moved(k)).unwrap_or(first);
    let start = entries.iter().position(|(k, _)| moved(k)).unwrap_or(first);
    let flash_at = entries.iter().position(|(k, _)| key(k).is_some_and(|k| k.as_str() == "flash"));
    let passes = entries[start..=last].iter().any(|(k, v)| !moved(k) && !is_pure(v))
        || flash_at.is_some_and(|f| !is_constant(&entries[f].1) && entries[f + 1..].iter().any(|(k, v)| typed(k) && !is_pure(v)));
    if passes {
        refuse(e, format!("a flash type option of `{}` stands among options whose values run code", method.as_str()));
        return;
    }
    let mut values = Vec::new();
    let mut written = false;
    let mut given = None;
    let mut rest = Vec::new();
    let mut at = 0;
    for (k, v) in std::mem::take(entries) {
        if typed(&k) {
            if !written {
                at = rest.len();
                written = true;
            }
            if !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } }) {
                values.push((k, v));
            }
        } else if key(&k).is_some_and(|k| k.as_str() == "flash") {
            given = Some((rest.len(), v));
        } else {
            rest.push((k, v));
        }
    }
    let flash_key = || Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("flash") } });
    if values.is_empty() {
        if let Some((at, v)) = given {
            rest.insert(at, (flash_key(), v));
        }
        if rest.is_empty() {
            args.pop();
        } else {
            *entries = rest;
            *kwargs = true;
        }
        return;
    }
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        let parenthesized = !args.is_empty();
        Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized })
    };
    let or = |left: Expr, right: ExprNode| {
        Expr::new(span, ExprNode::BoolOp { op: BoolOpKind::Or, surface: BoolOpSurface::Symbol, left, right: Expr::new(span, right) })
    };
    // Rails writes a type only when its value is true, so `error: nil` leaves the message the flash has.
    let sparse = !values.iter().all(|(_, v)| is_truthy(v));
    let values = values
        .into_iter()
        .map(|(k, v)| if is_truthy(&v) { (k, v) } else { (k, or(v, ExprNode::Lit { value: Literal::Nil })) })
        .collect();
    let mut flash = Expr::new(span, ExprNode::Hash { entries: values, kwargs: false });
    if sparse {
        flash = send(flash, "compact", vec![]);
    }
    if let Some((_, given)) = given {
        let given = if matches!(&*given.node, ExprNode::Hash { .. }) {
            given
        } else {
            or(given, ExprNode::Hash { entries: vec![], kwargs: false })
        };
        flash = send(flash, "merge", vec![given]);
    }
    rest.insert(at, (flash_key(), flash));
    *entries = rest;
    *kwargs = true;
}
