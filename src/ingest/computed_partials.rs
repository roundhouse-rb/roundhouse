//! A view's `render partial: <computed>, locals: …` whose name an app
//! helper writes (maybe's `render partial:
//! permitted_import_configuration_path(@import), locals: { import: @import }`
//! over `"import/configurations/#{import.type.underscore}"`) becomes a
//! `case` over the partials that name can reach:
//!
//! ```erb
//! <% case permitted_import_configuration_path(@import) %>
//! <% when "import/configurations/account_import" %><%= render partial: "import/configurations/account_import", locals: … %>
//! …
//! <% else %><% raise ActionView::MissingTemplate, … %>
//! <% end %>
//! ```
//!
//! Each arm is then an ordinary named render, so the partial's ivars,
//! locals and lowering follow it as they follow any other. The candidates
//! are the partials whose name every value the helper returns can spell: a
//! String literal, or an interpolation whose literal head names a
//! directory (`"dir/#{…}"`, with a literal tail when it has one). A name
//! the helper computes any other way is left as written, and
//! `analyze::diagnostics` reports it. A name outside the pool raises
//! `ActionView::MissingTemplate`, as Rails does for a partial that is not
//! there.

use crate::App;
use crate::expr::{Arm, Expr, ExprNode, InterpPart, LValue, Literal, Pattern};
use crate::ident::Symbol;

pub(super) fn dispatch(app: &mut App) {
    let partials: Vec<String> = {
        let mut names: Vec<String> = app
            .views
            .iter()
            .filter_map(|v| {
                let (dir, base) = v.name.as_str().rsplit_once('/')?;
                base.strip_prefix('_').map(|b| format!("{dir}/{b}"))
            })
            .collect();
        names.sort();
        names.dedup();
        names
    };
    let helpers: crate::det::HashMap<Symbol, Expr> = app
        .library_classes
        .iter()
        .filter(|lc| lc.is_module && (app.helper_modules.contains(&lc.name) || lc.name.0.as_str().ends_with("Helper")))
        .flat_map(|lc| lc.methods.iter())
        .filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance)
        .map(|m| (m.name.clone(), m.body.clone()))
        .collect();
    let passed_locals = collect_passed_partial_locals(app, &partials);
    for view in &mut app.views {
        let dir = view.name.as_str().rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        let self_partial = view
            .name
            .as_str()
            .rsplit_once('/')
            .and_then(|(d, b)| b.strip_prefix('_').map(|b| format!("{d}/{b}")));
        let local_aliases = collect_local_assign_aliases(&view.body);
        let local_ctx = LocalPartialCtx {
            self_partial: self_partial.as_deref(),
            passed_locals: &passed_locals,
            local_aliases: &local_aliases,
        };
        rewrite(&mut view.body, &dir, &partials, &helpers, &local_ctx);
    }
}

struct LocalPartialCtx<'a> {
    self_partial: Option<&'a str>,
    passed_locals: &'a crate::det::HashMap<(String, String), Vec<(String, String)>>,
    local_aliases: &'a crate::det::HashMap<String, String>,
}

fn resolve_partial_name(name: &str, dir: &str) -> String {
    if name.contains('/') || dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn collect_passed_partial_locals(
    app: &App,
    partials: &[String],
) -> crate::det::HashMap<(String, String), Vec<(String, String)>> {
    let mut out: crate::det::HashMap<(String, String), Vec<(String, String)>> = Default::default();
    let partial_set: crate::det::HashSet<&str> = partials.iter().map(|s| s.as_str()).collect();
    fn visit(
        e: &Expr,
        dir: &str,
        partial_set: &crate::det::HashSet<&str>,
        out: &mut crate::det::HashMap<(String, String), Vec<(String, String)>>,
    ) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node
            && method.as_str() == "render"
            && !args.is_empty()
        {
            let mut target_partial: Option<String> = None;
            let mut local_entries: Option<&[(Expr, Expr)]> = None;
            if let ExprNode::Lit { value: Literal::Str { value } } = &*args[0].node {
                target_partial = Some(resolve_partial_name(value, dir));
                if let Some(ExprNode::Hash { entries, .. }) = args.get(1).map(|a| &*a.node) {
                    local_entries = Some(entries.as_slice());
                }
            } else if let ExprNode::Hash { entries, .. } = &*args[0].node {
                if let Some((_, v)) = entries.iter().find(|(k, _)| is_sym(k, "partial"))
                    && let ExprNode::Lit { value: Literal::Str { value } } = &*v.node
                {
                    target_partial = Some(resolve_partial_name(value, dir));
                    if let Some((_, lv)) = entries.iter().find(|(k, _)| is_sym(k, "locals"))
                        && let ExprNode::Hash { entries: le, .. } = &*lv.node
                    {
                        local_entries = Some(le.as_slice());
                    }
                }
            }
            if let (Some(target), Some(entries)) = (target_partial, local_entries)
                && partial_set.contains(target.as_str())
            {
                let target_dir = target.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                for (k, v) in entries {
                    let key_name = match &*k.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
                        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
                        _ => None,
                    };
                    if let (Some(key_name), ExprNode::Lit { value: Literal::Str { value: val_str } }) =
                        (key_name, &*v.node)
                    {
                        let resolved = resolve_partial_name(val_str, target_dir);
                        if partial_set.contains(resolved.as_str()) {
                            let entry = out.entry((target.clone(), key_name.to_string())).or_default();
                            let pair = (val_str.clone(), resolved);
                            if !entry.contains(&pair) {
                                entry.push(pair);
                            }
                        }
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| visit(c, dir, partial_set, out));
    }
    for view in &app.views {
        let dir = view.name.as_str().rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        visit(&view.body, dir, &partial_set, &mut out);
    }
    for ctrl in &app.controllers {
        let dir = ctrl.name.0.as_str();
        for action in ctrl.actions() {
            visit(&action.body, dir, &partial_set, &mut out);
        }
    }
    out
}

fn collect_local_assign_aliases(body: &Expr) -> crate::det::HashMap<String, String> {
    let mut aliases: crate::det::HashMap<String, String> = Default::default();
    fn visit(e: &Expr, aliases: &mut crate::det::HashMap<String, String>) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node
            && let ExprNode::Send { recv: Some(r), method, args, .. } = &*value.node
            && matches!(&*r.node, ExprNode::Send { recv: None, method: m, args: a, .. } if m.as_str() == "local_assigns" && a.is_empty())
            && matches!(method.as_str(), "[]" | "fetch")
            && let Some(first) = args.first()
        {
            let key = match &*first.node {
                ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
                _ => None,
            };
            if let Some(k) = key {
                aliases.insert(name.as_str().to_string(), k);
            }
        }
        e.node.for_each_child(&mut |c| visit(c, aliases));
    }
    visit(body, &mut aliases);
    aliases
}

fn rewrite(
    e: &mut Expr,
    dir: &str,
    partials: &[String],
    helpers: &crate::det::HashMap<Symbol, Expr>,
    local_ctx: &LocalPartialCtx<'_>,
) {
    if let ExprNode::Seq { exprs } = &mut *e.node {
        let mut out = Vec::with_capacity(exprs.len());
        for mut stmt in std::mem::take(exprs) {
            match dispatched(&stmt, dir, partials, helpers, local_ctx) {
                Some(stmts) => out.extend(stmts),
                None => {
                    rewrite(&mut stmt, dir, partials, helpers, local_ctx);
                    out.push(stmt);
                }
            }
        }
        *exprs = out;
        return;
    }
    e.node.for_each_child_mut(&mut |c| rewrite(c, dir, partials, helpers, local_ctx));
}

/// `_buf = _buf + (render(partial: <computed>, …)).to_s` as the name bound once, then the `case` over its pool.
fn dispatched(
    e: &Expr,
    dir: &str,
    partials: &[String],
    helpers: &crate::det::HashMap<Symbol, Expr>,
    local_ctx: &LocalPartialCtx<'_>,
) -> Option<Vec<Expr>> {
    let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node else { return None };
    if name.as_str() != "_buf" {
        return None;
    }
    let ExprNode::Send { method, args, .. } = &*value.node else { return None };
    if method.as_str() != "+" {
        return None;
    }
    let ExprNode::Send { recv: Some(rendered), method: to_s, .. } = &*args.first()?.node else { return None };
    if to_s.as_str() != "to_s" {
        return None;
    }
    if let Some(stmts) = dispatched_local_partial(e, rendered, partials, local_ctx) {
        return Some(stmts);
    }
    let computed = computed_partial(rendered)?;
    let pool = pool(computed, dir, partials, helpers)?;
    let span = e.span;
    // Not the computed call again in the error: a helper with an effect would run twice.
    let local = Symbol::from(format!("__partial_name_{}", span.start));
    let read = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: local.clone() });
    let bind = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: local }, value: computed.clone() });
    let mut arms: Vec<Arm> = pool
        .iter()
        .map(|(spelled, resolved)| {
            let mut body = e.clone();
            name_partial(&mut body, resolved);
            Arm { pattern: Pattern::Lit { value: Literal::Str { value: spelled.clone() } }, guard: None, body }
        })
        .collect();
    let mut error = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("MissingTemplate")] });
    error.decisions |= crate::expr::GENERATED_CONST_REF;
    let message = Expr::new(span, ExprNode::StringInterp { parts: vec![
        InterpPart::Text { value: "Missing partial ".into() },
        InterpPart::Expr { expr: read.clone() },
    ] });
    let raised = Expr::new(span, ExprNode::Send { recv: None, method: Symbol::from("raise"), args: vec![error, message], block: None, parenthesized: false });
    arms.push(Arm { pattern: Pattern::Wildcard, guard: None, body: raised });
    Some(vec![bind, Expr::new(span, ExprNode::Case { scrutinee: read, arms })])
}

/// The `partial:` value of a block-less `render(partial: …)` whose name is neither a literal nor a variable (the forms
/// the view lowering already reads).
fn computed_partial(rendered: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*rendered.node else { return None };
    if method.as_str() != "render" || args.len() != 1 {
        return None;
    }
    let ExprNode::Hash { entries, .. } = &*args[0].node else { return None };
    let (_, value) = entries.iter().find(|(k, _)| is_sym(k, "partial"))?;
    if !entries.iter().all(|(k, _)| is_sym(k, "partial") || is_sym(k, "locals")) {
        return None;
    }
    (!matches!(&*value.node, ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. })).then_some(value)
}

fn is_sym(k: &Expr, name: &str) -> bool {
    matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name)
}

fn name_partial(e: &mut Expr, name: &str) {
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &mut *e.node
        && method.as_str() == "render"
    {
        if let Some(ExprNode::Hash { entries, .. }) = args.first_mut().map(|a| &mut *a.node) {
            for (k, v) in entries.iter_mut() {
                if is_sym(k, "partial") {
                    *v = Expr::new(v.span, ExprNode::Lit { value: Literal::Str { value: name.to_string() } });
                    v.ty = Some(crate::ty::Ty::Str);
                }
            }
            return;
        }
        if let Some(first) = args.first_mut() {
            *first = Expr::new(first.span, ExprNode::Lit { value: Literal::Str { value: name.to_string() } });
            first.ty = Some(crate::ty::Ty::Str);
            return;
        }
    }
    e.node.for_each_child_mut(&mut |c| name_partial(c, name));
}

/// Match `render var, ...` or `render partial: var, ...` (optionally wrapped in
/// `if cond; render ...; end`) where `var` is a local carrying a partial path
/// passed by callers of the enclosing partial and no record partial `<plural>/<var>`
/// exists.
fn dispatched_local_partial(
    buf_stmt: &Expr,
    rendered: &Expr,
    partials: &[String],
    local_ctx: &LocalPartialCtx<'_>,
) -> Option<Vec<Expr>> {
    let self_partial = local_ctx.self_partial?;
    let (guard_cond, render_expr) = match &*rendered.node {
        ExprNode::If { cond, then_branch, else_branch }
            if matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil }) =>
        {
            (Some(cond), then_branch)
        }
        _ => (None, rendered),
    };
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*render_expr.node else {
        return None;
    };
    if method.as_str() != "render" || args.is_empty() {
        return None;
    }
    let var_expr = match &*args[0].node {
        ExprNode::Var { .. } => &args[0],
        ExprNode::Hash { entries, .. } => {
            let (_, v) = entries.iter().find(|(k, _)| is_sym(k, "partial"))?;
            if !matches!(&*v.node, ExprNode::Var { .. }) {
                return None;
            }
            v
        }
        _ => return None,
    };
    let ExprNode::Var { name: var_name, .. } = &*var_expr.node else { return None };
    let record_partial = format!("{}/{}", crate::naming::pluralize_snake(var_name.as_str()), var_name.as_str());
    if partials.iter().any(|p| p == &record_partial) {
        return None;
    }
    let local_key = local_ctx
        .local_aliases
        .get(var_name.as_str())
        .map(|s| s.as_str())
        .unwrap_or(var_name.as_str());
    let pool = local_ctx
        .passed_locals
        .get(&(self_partial.to_string(), local_key.to_string()))?;
    if pool.is_empty() {
        return None;
    }
    let span = buf_stmt.span;
    let buf_read = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("_buf") });
    let make_append = |resolved: &str| -> Expr {
        let mut r = render_expr.clone();
        name_partial(&mut r, resolved);
        let to_s = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(r),
                method: Symbol::from("to_s"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let plus = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(buf_read.clone()),
                method: Symbol::from("+"),
                args: vec![to_s],
                block: None,
                parenthesized: false,
            },
        );
        Expr::new(
            span,
            ExprNode::Assign {
                target: LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("_buf") },
                value: plus,
            },
        )
    };
    let mut arms: Vec<Arm> = pool
        .iter()
        .map(|(spelled, resolved)| Arm {
            pattern: Pattern::Lit { value: Literal::Str { value: spelled.clone() } },
            guard: None,
            body: make_append(resolved),
        })
        .collect();
    let mut error = Expr::new(
        span,
        ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("MissingTemplate")] },
    );
    error.decisions |= crate::expr::GENERATED_CONST_REF;
    let message = Expr::new(
        span,
        ExprNode::StringInterp {
            parts: vec![
                InterpPart::Text { value: "Missing partial ".into() },
                InterpPart::Expr { expr: var_expr.clone() },
            ],
        },
    );
    let raised = Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("raise"),
            args: vec![error, message],
            block: None,
            parenthesized: false,
        },
    );
    arms.push(Arm { pattern: Pattern::Wildcard, guard: None, body: raised });
    let case_expr = Expr::new(span, ExprNode::Case { scrutinee: var_expr.clone(), arms });
    let final_stmt = match guard_cond {
        Some(cond) => Expr::new(
            span,
            ExprNode::If {
                cond: cond.clone(),
                then_branch: case_expr,
                else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            },
        ),
        None => case_expr,
    };
    Some(vec![final_stmt])
}

/// The partials `computed` can name, each as the helper spells it and as the render resolves it, or `None` when
/// some value it may take is not a spelling read here.
fn pool(computed: &Expr, dir: &str, partials: &[String], helpers: &crate::det::HashMap<Symbol, Expr>) -> Option<Vec<(String, String)>> {
    let values = match &*computed.node {
        ExprNode::StringInterp { .. } => vec![computed],
        ExprNode::Send { recv: None, method, block: None, .. } => {
            let body = helpers.get(method)?;
            let mut out = Vec::new();
            early_returns(body, &mut out)?;
            returned(body, &mut out)?;
            out
        }
        _ => return None,
    };
    let mut pool: Vec<(String, String)> = Vec::new();
    for value in values {
        let names: Vec<(String, String)> = match &*value.node {
            ExprNode::Lit { value: Literal::Str { value } } => {
                let resolved = if value.contains('/') { value.clone() } else { format!("{dir}/{value}") };
                partials.iter().filter(|p| **p == resolved).map(|p| (value.clone(), p.clone())).collect()
            }
            ExprNode::StringInterp { parts } => {
                let InterpPart::Text { value: head } = parts.first()? else { return None };
                if !head.contains('/') {
                    return None;
                }
                let tail = match parts.last() {
                    Some(InterpPart::Text { value }) if parts.len() > 1 => value.as_str(),
                    _ => "",
                };
                partials
                    .iter()
                    .filter(|p| p.len() >= head.len() + tail.len() && p.starts_with(head.as_str()) && p.ends_with(tail))
                    .map(|p| (p.clone(), p.clone()))
                    .collect()
            }
            _ => return None,
        };
        for n in names {
            if !pool.contains(&n) {
                pool.push(n);
            }
        }
    }
    (!pool.is_empty()).then_some(pool)
}

/// The values of `return`s before the body's last statement; `None` past a `return` whose value is not read here.
fn early_returns<'a>(body: &'a Expr, out: &mut Vec<&'a Expr>) -> Option<()> {
    let mut ok = true;
    fn visit<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>, ok: &mut bool) {
        match &*e.node {
            ExprNode::Return { value } => {
                if returned(value, out).is_none() {
                    *ok = false;
                }
            }
            // A block's `return` leaves the helper, a lambda's only the lambda, and the IR spells both alike: neither is read.
            ExprNode::Lambda { body, .. } => {
                if contains_return(body) {
                    *ok = false;
                }
            }
            _ => e.node.for_each_child(&mut |c| visit(c, out, ok)),
        }
    }
    visit(body, out, &mut ok);
    ok.then_some(())
}

fn contains_return(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Return { .. });
    e.node.for_each_child(&mut |c| found = found || contains_return(c));
    found
}

/// Every value `body` may answer, leaving out what raises; `None` past a shape whose value is not read here.
fn returned<'a>(body: &'a Expr, out: &mut Vec<&'a Expr>) -> Option<()> {
    match &*body.node {
        ExprNode::Seq { exprs } => returned(exprs.last()?, out),
        ExprNode::If { then_branch, else_branch, .. } => {
            returned(then_branch, out)?;
            returned(else_branch, out)
        }
        ExprNode::Case { arms, .. } => arms.iter().try_for_each(|a| returned(&a.body, out)),
        ExprNode::Return { value } => returned(value, out),
        ExprNode::Send { recv: None, method, .. } if method.as_str() == "raise" => Some(()),
        ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. } => {
            out.push(body);
            Some(())
        }
        _ => None,
    }
}
