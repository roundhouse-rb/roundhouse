//! A `respond_to` arm for each request variant, in both of Rails' spellings (actionpack 8.1.4, `MimeResponds::Collector`):
//!
//! ```ruby
//! format.html do |variant|          format.html.phone { render :small }
//!   variant.phone { render :small } format.html.none { render :full }
//!   variant.none { render :full }
//! end
//! ```
//!
//! become one arm that asks the request, as `variant_templates` does for the templates themselves:
//!
//! ```ruby
//! format.html do
//!   if request.variant.empty? then render :full
//!   else case request.requested_variant(["phone"]) when "phone" then render :small else <the action's template> end end
//! end
//! ```
//!
//! `none` answers a request without a variant and `any` one no other name does; with neither, the action's own template does,
//! or 406 where it has none. A call without a block registers nothing. A shape this does not read stays as written, for the
//! `respond_to` lowering to refuse: a `request.variant =` inside the block, whose old value Rails has taken already, or a
//! template of the action's own that a subclass has, or that is of another format than HTML.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::ControllerBodyItem;
use crate::expr::{Arm, Expr, ExprNode, LValue, Literal, Pattern};
use crate::ident::Symbol;
use crate::span::Span;

pub(super) fn expand(app: &mut App) {
    let templates: HashSet<(String, String)> = app
        .views
        .iter()
        .map(|v| (v.name.as_str().to_string(), if v.jbuilder { "json".to_string() } else { v.format.as_str().to_string() }))
        .collect();
    let dir_of = |class: &str| crate::naming::underscore(class.strip_suffix("Controller").unwrap_or(class));
    let parents: HashMap<String, String> =
        app.controllers.iter().filter_map(|c| Some((c.name.0.as_str().to_string(), c.parent.as_ref()?.0.as_str().to_string()))).collect();
    let descends = |class: &str, from: &str| {
        let mut at = parents.get(class);
        for _ in 0..16 {
            match at {
                Some(parent) if parent == from => return true,
                Some(parent) => at = parents.get(parent),
                None => return false,
            }
        }
        false
    };
    let below: HashMap<String, Vec<String>> = app
        .controllers
        .iter()
        .map(|c| {
            let class = c.name.0.as_str();
            let dirs = app.controllers.iter().map(|d| d.name.0.as_str()).filter(|d| descends(d, class)).map(dir_of).collect();
            (class.to_string(), dirs)
        })
        .collect();
    for controller in &mut app.controllers {
        let class = controller.name.0.as_str().to_string();
        let dir = dir_of(&class);
        for item in &mut controller.body {
            if let ControllerBodyItem::Action { action, .. } = item {
                let name = action.name.clone();
                let own = |mime: &str| {
                    let has = |dir: &String| {
                        let page = format!("{dir}/{}", name.as_str());
                        templates.contains(&(page.clone(), mime.to_string()))
                            // One for a variant alone (`show.html+phone.erb`), which a request for it falls back to.
                            || templates.iter().any(|(view, format)| *view == page && format.strip_prefix(mime).is_some_and(|rest| rest.starts_with('+')))
                    };
                    match (has(&dir), below[&class].iter().any(has)) {
                        (true, _) if mime == "html" => Own::Html,
                        (false, false) => Own::Missing,
                        _ => Own::Unread,
                    }
                };
                rewrite(&mut action.body, &name, &own);
            }
        }
    }
}

/// The action's own template, for a request no arm answers.
#[derive(Clone, Copy, PartialEq)]
enum Own {
    Html,
    Missing,
    Unread,
}

type Variants = Vec<(String, Expr)>;

fn rewrite(expr: &mut Expr, action: &Symbol, own: &dyn Fn(&str) -> Own) {
    expr.node.for_each_child_mut(&mut |c| rewrite(c, action, own));
    let ExprNode::Send { recv: None, method, block: Some(block), .. } = &mut *expr.node else { return };
    if method.as_str() != "respond_to" {
        return;
    }
    let ExprNode::Lambda { params, body, .. } = &mut *block.node else { return };
    let [format] = params.as_slice() else { return };
    let format = format.clone();
    if sets_variant(body) {
        return;
    }
    let written = match &*body.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![body.clone()],
    };
    // Each arm's place, its call without the block, and the variants gathered for it so far.
    let mut arms: Vec<(usize, Expr, Variants)> = Vec::new();
    let mut out: Vec<Option<Expr>> = Vec::new();
    for statement in &written {
        let Some((arm, variants, inline)) = arm_variants(statement, &format) else {
            out.push(Some(statement.clone()));
            continue;
        };
        match arms.iter_mut().find(|(_, earlier, _)| mime_of(earlier) == mime_of(&arm)) {
            // `format.html.phone` adds to the collector its first call made; a second block for the format is not kept.
            Some((_, _, earlier)) if inline => earlier.extend(variants),
            Some(_) => {}
            None => {
                arms.push((out.len(), arm, variants));
                out.push(None);
            }
        }
    }
    let falls_back = |variants: &Variants| !variants.iter().any(|(name, _)| name == "any");
    if arms.is_empty() || arms.iter().any(|(_, arm, variants)| falls_back(variants) && own(mime_of(arm).as_str()) == Own::Unread) {
        return;
    }
    for (at, mut arm, variants) in arms {
        let span = arm.span;
        // No call gave a block, so none is registered: the arm is a bare `format.html`.
        if variants.is_empty() {
            out[at] = Some(arm);
            continue;
        }
        let chosen = choose(&variants, action, own(mime_of(&arm).as_str()) == Own::Html, span);
        let lambda = ExprNode::Lambda {
            params: Vec::new(),
            rest_param: None,
            extra_params: Vec::new(),
            block_param: None,
            block_locals: Vec::new(),
            body: chosen,
            block_style: crate::expr::BlockStyle::Do,
        };
        if let ExprNode::Send { block, .. } = &mut *arm.node {
            *block = Some(Expr::new(span, lambda));
        }
        out[at] = Some(arm);
    }
    let exprs: Vec<Expr> = out.into_iter().flatten().collect();
    *body = Expr::new(body.span, ExprNode::Seq { exprs });
}

fn mime_of(arm: &Expr) -> Symbol {
    match &*arm.node {
        ExprNode::Send { method, .. } => method.clone(),
        _ => Symbol::from(""),
    }
}

fn sets_variant(e: &Expr) -> bool {
    let mut found = match &*e.node {
        ExprNode::Send { recv: Some(_), method, .. } => method.as_str() == "variant=",
        ExprNode::Assign { target: LValue::Attr { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Attr { name, .. }, .. } => name.as_str() == "variant",
        _ => false,
    };
    e.node.for_each_child(&mut |c| found = found || sets_variant(c));
    found
}

fn is_local(e: &Expr, name: &Symbol) -> bool {
    matches!(&*e.node, ExprNode::Var { name: n, .. } if n == name)
        || matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. } if method == name && args.is_empty())
}

/// The format's call without a block, what a statement of the `respond_to` block registers under it, and whether it is written
/// inline (`format.html.phone { … }`).
fn arm_variants(statement: &Expr, format: &Symbol) -> Option<(Expr, Variants, bool)> {
    let ExprNode::Send { recv: Some(recv), args, block, .. } = &*statement.node else { return None };
    if let ExprNode::Send { recv: Some(collector), args: mimes, block: None, .. } = &*recv.node
        && is_local(collector, format)
        && mimes.is_empty()
    {
        return Some((recv.clone(), registered(statement)?, true));
    }
    if !is_local(recv, format) || !args.is_empty() {
        return None;
    }
    let ExprNode::Lambda { params, extra_params, body, .. } = &*block.as_ref()?.node else { return None };
    let ([variant], true) = (params.as_slice(), extra_params.is_empty()) else { return None };
    let statements = match &*body.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![body.clone()],
    };
    let mut variants = Variants::new();
    for statement in &statements {
        let ExprNode::Send { recv: Some(on), .. } = &*statement.node else { return None };
        if !is_local(on, variant) {
            return None;
        }
        variants.extend(registered(statement)?);
    }
    let mut arm = statement.clone();
    if let ExprNode::Send { block, .. } = &mut *arm.node {
        *block = None;
    }
    Some((arm, variants, false))
}

/// `variant.phone { … }`, `variant.any(:tablet, :phone) { … }` or `variant.any { … }`.
fn registered(call: &Expr) -> Option<Variants> {
    let ExprNode::Send { method, args, block, .. } = &*call.node else { return None };
    let Some(block) = block else { return Some(Vec::new()) };
    let ExprNode::Lambda { params, extra_params, body, .. } = &*block.node else { return None };
    if !params.is_empty() || !extra_params.is_empty() {
        return None;
    }
    let name = method.as_str();
    if !name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()) {
        return None;
    }
    if !matches!(name, "any" | "all") {
        return args.is_empty().then(|| vec![(name.to_string(), body.clone())]);
    }
    if args.is_empty() {
        return Some(vec![("any".to_string(), body.clone())]);
    }
    args.iter()
        .map(|arg| match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some((value.as_str().to_string(), body.clone())),
            _ => None,
        })
        .collect()
}

fn choose(variants: &Variants, action: &Symbol, has_template: bool, span: Span) -> Expr {
    let own_template = || {
        if has_template {
            let name = Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: action.clone() } });
            Expr::new(span, ExprNode::Send { recv: None, method: Symbol::from("render"), args: vec![name], block: None, parenthesized: true })
        } else {
            let status = Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("not_acceptable") } });
            Expr::new(span, ExprNode::Send { recv: None, method: Symbol::from("head"), args: vec![status], block: None, parenthesized: true })
        }
    };
    // The last registered under a name is the one Rails keeps.
    let of = |name: &str| variants.iter().rev().find(|(n, _)| n == name).map(|(_, body)| body.clone());
    let mut names: Vec<&str> = Vec::new();
    for (name, _) in variants {
        if !matches!(name.as_str(), "none" | "any" | "all") && !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    let otherwise = of("any").unwrap_or_else(own_template);
    let ask = |recv: Option<Expr>, method: &str| {
        Expr::new(span, ExprNode::Send { recv, method: Symbol::from(method), args: Vec::new(), block: None, parenthesized: false })
    };
    let given = if names.is_empty() {
        otherwise.clone()
    } else {
        let text = |value: &str| Literal::Str { value: value.to_string() };
        let listed = names.iter().map(|name| Expr::new(span, ExprNode::Lit { value: text(name) })).collect();
        let mut scrutinee = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(ask(None, "request")),
                method: Symbol::from("requested_variant"),
                args: vec![Expr::new(span, ExprNode::Array { elements: listed, style: crate::expr::ArrayStyle::Brackets })],
                block: None,
                parenthesized: true,
            },
        );
        scrutinee.ty = Some(crate::ty::Ty::Str);
        let mut arms: Vec<Arm> = names
            .iter()
            .map(|name| Arm { pattern: Pattern::Lit { value: text(name) }, guard: None, body: of(name).expect("a registered name") })
            .collect();
        arms.push(Arm { pattern: Pattern::Wildcard, guard: None, body: otherwise });
        Expr::new(span, ExprNode::Case { scrutinee, arms })
    };
    let Some(none) = of("none") else { return given };
    let mut without = ask(Some(ask(Some(ask(None, "request")), "variant")), "empty?");
    without.ty = Some(crate::ty::Ty::Bool);
    Expr::new(span, ExprNode::If { cond: without, then_branch: none, else_branch: given })
}
