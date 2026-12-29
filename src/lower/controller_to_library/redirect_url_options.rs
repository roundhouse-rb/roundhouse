//! `redirect_to action: :show, id: 5` goes to the URL Rails' `url_for` writes for those options in this request. On the
//! ruby family the redirect is handed it:
//!
//!   redirect_to(self.url_from_path(RouteHelpers.path_for_redirect(self.controller_path, self.action_name, { action: :show, id: 5 }, @path_parameters)))
//!
//! `url_for(action: :show, id: 5)` in a controller is that URL itself, or the path with `only_path: true`.
//!
//! `url_for(params.permit(:q).merge(page: 2))`, a Hash only the run knows, is the same path, in a view and a helper too. What
//! else such a Hash may name (`host:`, `format:`) raises there (`RouteHelpers.path_for_options`).
//!
//! Only a route its path alone decides is resolved. Where one of the action's routes holds the options to a default or a
//! requirement too, or has a `(.:part)`, where the request's own route has a default for one of their parts, or where the
//! app's `default_url_options` name more than a host, the redirect raises, as every one of a Hash did.

use super::{ancestor_chain, descendant_method_names};
use super::rewrites::{const_path, sym_or_str_arg};
use super::util::map_expr;
use crate::App;
use crate::build_target::BuildTarget;
use crate::dialect::{Controller, ControllerBodyItem, LibraryFunction};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::lower::routes::FlatRoute;
use crate::ty::Ty;

const RESOLVER: &str = "path_for_redirect";
const URL_FOR: &str = "url_for";
const RUN_RESOLVER: &str = "path_for_options";

pub fn lower_for_target(app: &App, target: BuildTarget) -> Option<App> {
    if !matches!(target, BuildTarget::Spinel | BuildTarget::Ruby | BuildTarget::Jruby)
        || !(app.controllers.iter().any(|c| any_body(c, &|e| url_options(e).is_some() || hash_of_the_run(e).is_some() || plain_redirect(e).is_some()))
            || outside_controllers(app).any(|e| within(e, &|e| hash_of_the_run(e).is_some())))
        || crate::lower::route_param_recall::urls_default_more_than_a_host(app)
    {
        return None;
    }
    let mut lowered = app.clone();
    for (at, controller) in lowered.controllers.iter_mut().enumerate() {
        let url_for = !defines_url_for(&app.controllers[at], &app.controllers);
        for item in &mut controller.body {
            match item {
                ControllerBodyItem::Action { action, .. } => action.body = rewrite(&action.body, url_for),
                // A filter's or a rescue's block.
                ControllerBodyItem::Unknown { expr, .. } => *expr = rewrite(expr, url_for),
                _ => {}
            }
        }
    }
    for view in &mut lowered.views {
        view.body = rewrite_outside(&view.body);
    }
    let helpers = lowered.helper_modules.clone();
    for method in lowered.library_classes.iter_mut().filter(|lc| helpers.contains(&lc.name)).flat_map(|lc| lc.methods_mut()) {
        if method.name.as_str() != URL_FOR {
            method.body = rewrite_outside(&method.body);
        }
    }
    Some(lowered)
}

/// The views' bodies and the helpers', where `url_for` answers a path.
fn outside_controllers(app: &App) -> impl Iterator<Item = &Expr> {
    let helpers = app.library_classes.iter().filter(|lc| app.helper_modules.contains(&lc.name)).flat_map(|lc| lc.methods());
    app.views.iter().map(|v| &v.body).chain(helpers.map(|m| &m.body))
}

/// The argument of a `url_for` that is a Hash the source does not write out.
fn hash_of_the_run(e: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node else { return None };
    let [arg] = args.as_slice() else { return None };
    let hash = match &*arg.node {
        ExprNode::Hash { .. } => false,
        ExprNode::Send { recv: Some(_), method, .. } => matches!(
            method.as_str(),
            "merge" | "reverse_merge" | "with_defaults" | "except" | "slice" | "to_unsafe_h" | "to_unsafe_hash" | "query_parameters"
        ),
        _ => matches!(arg.ty, Some(Ty::Hash { .. })),
    };
    (method.as_str() == URL_FOR && hash).then_some(arg)
}

fn rewrite_outside(body: &Expr) -> Expr {
    map_expr(body, &|e| {
        let options = hash_of_the_run(e)?;
        let send = |recv: Expr, name: &str, args: Vec<Expr>| {
            let parenthesized = !args.is_empty();
            Expr::new(e.span, ExprNode::Send { recv: Some(recv), method: Symbol::from(name), args, block: None, parenthesized })
        };
        let running = || send(const_path(&["ActionController", "Current"], e.span), "controller", vec![]);
        let asked = vec![
            send(running(), "controller_path", vec![]),
            send(running(), "action_name", vec![]),
            send(rewrite_outside(options), "to_h", vec![]),
            send(running(), "path_parameters", vec![]),
        ];
        Some(send(const_path(&["RouteHelpers"], e.span), RUN_RESOLVER, asked))
    })
}

/// Whether a `url_for` called in the controller may be the app's: its own, a parent's or a subclass's.
fn defines_url_for(controller: &Controller, all: &[Controller]) -> bool {
    let defines = |c: &Controller| c.actions().any(|a| a.name.as_str() == URL_FOR);
    defines(controller)
        || ancestor_chain(controller, all).into_iter().any(defines)
        || descendant_method_names(controller, all).contains(&Symbol::from(URL_FOR))
}

fn within(e: &Expr, holds: &dyn Fn(&Expr) -> bool) -> bool {
    let mut found = holds(e);
    e.node.for_each_child(&mut |child| found = found || within(child, holds));
    found
}

fn any_body(controller: &Controller, holds: &dyn Fn(&Expr) -> bool) -> bool {
    controller.body.iter().any(|item| match item {
        ControllerBodyItem::Action { action, .. } => within(&action.body, holds),
        ControllerBodyItem::Unknown { expr, .. } => within(expr, holds),
        _ => false,
    })
}

/// A `status:` among the options is the response's, as `redirect_to` reads it.
fn rewrite(body: &Expr, url_for: bool) -> Expr {
    map_expr(body, &|e| {
        if let Some(plain) = plain_redirect(e) {
            return Some(rewrite(&plain, url_for));
        }
        if url_for && let Some(options) = hash_of_the_run(e) {
            let send = |recv: Expr, name: &str, args: Vec<Expr>| {
                let parenthesized = !args.is_empty();
                Expr::new(e.span, ExprNode::Send { recv: Some(recv), method: Symbol::from(name), args, block: None, parenthesized })
            };
            let own = |name: &str, args| send(Expr::new(e.span, ExprNode::SelfRef), name, args);
            let recall = Expr::new(e.span, ExprNode::Ivar { name: Symbol::from("path_parameters") });
            let asked = vec![own("controller_path", vec![]), own("action_name", vec![]), send(rewrite(options, url_for), "to_h", vec![]), recall];
            return Some(own("url_from_path", vec![send(const_path(&["RouteHelpers"], e.span), RUN_RESOLVER, asked)]));
        }
        let entries = url_options(e)?;
        let ExprNode::Send { method, args, .. } = &*e.node else { return None };
        if method.as_str() == URL_FOR && !url_for {
            return None;
        }
        // A value's own `url_for` too: `map_expr` does not go into what replaces a call.
        let options: Vec<(Expr, Expr)> = entries.iter().map(|(key, value)| (key.clone(), rewrite(value, url_for))).collect();
        let call = |recv, method: Symbol, args: Vec<Expr>| {
            let parenthesized = !args.is_empty();
            Expr::new(e.span, ExprNode::Send { recv, method, args, block: None, parenthesized })
        };
        // On `self`: an action's local can have the name.
        let own = |name: &str, args| call(Some(Expr::new(e.span, ExprNode::SelfRef)), Symbol::from(name), args);
        if method.as_str() == URL_FOR {
            let (path_only, route): (Vec<_>, Vec<_>) = options.iter().cloned().partition(|(key, _)| sym_or_str_arg(key).as_deref() == Some("only_path"));
            let (site, route): (Vec<_>, Vec<_>) = route.into_iter().partition(|(key, _)| names_the_site(key));
            let options = Expr::new(args[0].span, ExprNode::Hash { entries: route, kwargs: false });
            let recall = Expr::new(e.span, ExprNode::Ivar { name: Symbol::from("path_parameters") });
            let asked = vec![own("controller_path", vec![]), own("action_name", vec![]), options, recall];
            let path = call(Some(const_path(&["RouteHelpers"], e.span)), Symbol::from(RESOLVER), asked);
            let bare = path_only.last().is_some_and(|(_, value)| matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { value: true } }));
            return Some(if bare { path } else { at_site(&own, path, &site, e.span) });
        }
        let hash = |entries, kwargs| Expr::new(args[0].span, ExprNode::Hash { entries, kwargs });
        let (status, route): (Vec<_>, Vec<_>) = options.iter().cloned().partition(|(key, _)| sym_or_str_arg(key).as_deref() == Some("status"));
        let (_, route): (Vec<_>, Vec<_>) = route.into_iter().partition(|(key, _)| sym_or_str_arg(key).as_deref() == Some("only_path"));
        let (site, route): (Vec<_>, Vec<_>) = route.into_iter().partition(|(key, _)| names_the_site(key));
        let recall = Expr::new(e.span, ExprNode::Ivar { name: Symbol::from("path_parameters") });
        let asked = vec![own("controller_path", vec![]), own("action_name", vec![]), hash(route, false), recall];
        let path = call(Some(const_path(&["RouteHelpers"], e.span)), Symbol::from(RESOLVER), asked);
        let response = if status.is_empty() { args[1..].iter().map(|arg| rewrite(arg, url_for)).collect() } else { vec![hash(status, true)] };
        Some(call(None, method.clone(), std::iter::once(at_site(&own, path, &site, e.span)).chain(response).collect()))
    })
}

fn names_the_site(key: &Expr) -> bool {
    matches!(sym_or_str_arg(key).as_deref(), Some("host" | "protocol" | "port"))
}

fn at_site(own: &dyn Fn(&str, Vec<Expr>) -> Expr, path: Expr, site: &[(Expr, Expr)], span: crate::span::Span) -> Expr {
    if site.is_empty() {
        return own("url_from_path", vec![path]);
    }
    // By Symbols, as the runtime reads them.
    let entries = site
        .iter()
        .filter_map(|(key, value)| {
            let name = Symbol::from(sym_or_str_arg(key)?.as_str());
            Some((Expr::new(key.span, ExprNode::Lit { value: Literal::Sym { value: name } }), value.clone()))
        })
        .collect();
    own("url_at_site", vec![path, Expr::new(span, ExprNode::Hash { entries, kwargs: false })])
}

/// `redirect_to` as its other spellings read: a proc's own answer, and `{ status: 301 }` written as a Hash of its own.
fn plain_redirect(e: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: None, method, args, block: None, parenthesized } = &*e.node else { return None };
    if method.as_str() != "redirect_to" {
        return None;
    }
    let mut args = args.clone();
    // Given nothing, Rails goes by no options: to the action itself.
    let mut changed = args.is_empty();
    if changed {
        args.push(Expr::new(e.span, ExprNode::Hash { entries: Vec::new(), kwargs: false }));
    }
    let asked = args.first().and_then(proc_body);
    // Not beside a value the call would work out: Rails runs the proc after it.
    let settled = args[1..].iter().all(|arg| match &*arg.node {
        ExprNode::Hash { entries, .. } => entries.iter().all(|(key, value)| [key, value].iter().all(|e| matches!(&*e.node, ExprNode::Lit { .. }))),
        node => matches!(node, ExprNode::Lit { .. }),
    });
    if let Some(body) = asked.filter(|_| settled) {
        args[0] = body;
        changed = true;
    }
    if let [_, response] = args.as_mut_slice()
        && let ExprNode::Hash { kwargs, .. } = &mut *response.node
        && !*kwargs
    {
        *kwargs = true;
        changed = true;
    }
    changed.then(|| Expr::new(e.span, ExprNode::Send { recv: None, method: method.clone(), args, block: None, parenthesized: *parenthesized }))
}

/// The one expression of `proc { … }` or `-> { … }`, which Rails runs in the controller.
fn proc_body(e: &Expr) -> Option<Expr> {
    let lambda = match &*e.node {
        ExprNode::Send { recv: None, method, args, block: Some(block), .. } if matches!(method.as_str(), "proc" | "lambda") && args.is_empty() => block,
        ExprNode::Lambda { .. } => e,
        _ => return None,
    };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*lambda.node else { return None };
    (params.is_empty() && extra_params.is_empty() && block_locals.is_empty() && !matches!(&*body.node, ExprNode::Seq { .. })).then(|| body.clone())
}

/// The url options `redirect_to` or `url_for` is given: a Hash literal, its keys the route's or the query's. Not `redirect_back`'s
/// fallback, which is asked only without a referer.
fn url_options(e: &Expr) -> Option<&[(Expr, Expr)]> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node else { return None };
    let url_for = method.as_str() == URL_FOR && args.len() == 1;
    let ExprNode::Hash { entries, .. } = &*args.first().filter(|_| url_for || method.as_str() == "redirect_to")?.node else { return None };
    let of_the_route = |(key, value): &(Expr, Expr)| match sym_or_str_arg(key).as_deref() {
        Some("only_path") if url_for => matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { .. } }),
        // `true` leaves a redirect's Location a bare path, which the runtime's would make whole.
        Some("only_path") => matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { value: false } }),
        // Not another scheme: `javascript://` on this very host passes the check of the host.
        Some("protocol") => matches!(&*value.node, ExprNode::Lit { value } if matches!(
            match value { Literal::Str { value } => value.to_string(), Literal::Sym { value } => value.as_str().to_string(), _ => String::new() }
                .trim_end_matches(['/', ':']),
            "http" | "https"
        )),
        // A query's part to `url_for`, which answers no response.
        Some("status") if url_for => true,
        // Not a call's answer, which would be asked after the route's options.
        Some("status") => args.len() == 1 && matches!(&*value.node, ExprNode::Lit { .. }),
        // The rest of a URL, which the resolver does not write: such a Hash stays as written.
        Some(
            "subdomain" | "domain" | "tld_length" | "trailing_slash" | "params" | "script_name"
            | "original_script_name" | "path_params" | "use_route" | "format",
        ) => false,
        key => key.is_some(),
    };
    // The site's values are read after the route's: only where no value does anything is the order lost on no one.
    let quiet = |value: &Expr| matches!(&*value.node, ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. });
    let named = entries.iter().any(|(key, _)| names_the_site(key));
    let in_order = !named || entries.iter().all(|(_, value)| quiet(value)) || entries.iter().all(|(key, value)| !names_the_site(key) || matches!(&*value.node, ExprNode::Lit { .. }));
    (in_order && entries.iter().all(of_the_route)).then_some(entries)
}

/// A path cut at the parts it names, `:name` and `*rest`: the text before each, its name and whether it takes the rest of
/// the path; then the text after the last.
fn cut(path: &str) -> (Vec<(&str, &str, bool)>, &str) {
    let mut parts = Vec::new();
    let mut tail = path;
    while let Some(at) = tail.find([':', '*']) {
        let (before, named) = (&tail[..at], &tail[at + 1..]);
        let end = named.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(named.len());
        parts.push((before, &named[..end], tail[at..].starts_with('*')));
        tail = &named[end..];
    }
    (parts, tail)
}

/// The parameters a route gives without a part of its path, but the format.
fn defaults(route: &FlatRoute) -> impl Iterator<Item = &str> {
    let given = route.request_defaults.iter().map(|(name, _, _)| name.as_str()).chain(route.param_defaults.iter().map(|(name, _)| name.as_str()));
    given.filter(|name| name.trim_end_matches(['!', '?', '~']) != "format" && *name != crate::dialect::FORMAT_REQUIREMENT)
}

/// Nothing but its path decides whether the options are this route's, and the paths it is expanded into hold every part.
fn by_path_alone(route: &FlatRoute) -> bool {
    defaults(route).next().is_none()
        && route.int_params.is_empty()
        && route.constraints.is_empty()
        && !route.format_required
        && !route.source_path.replace("(.:format)", "").contains("(.")
}

/// `RouteHelpers.path_for_redirect(controller, action, options, recall)`: the path Rails' route generation (Journey) writes
/// for url options in a request of controller#action, whose path parameters `recall` holds.
///
/// The request's controller and action stand for the ones the options leave out, but options that name a controller, or a
/// nil action, ask for the index. A named controller is looked up beside the request's own, or from the root when it starts
/// with `/`. A candidate is a route of that controller#action, whatever its verb, with every required part among the
/// options or the recalled parameters; the one with most parts supplied wins, the first written on a tie. An optional part
/// is written when the options name it or a later one. The rest of the options is the query, less the nils.
pub(crate) fn resolver(app: &App, module_path: &[Symbol], flat: &[FlatRoute]) -> Option<LibraryFunction> {
    let asks = |e: &Expr| matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), RESOLVER | RUN_RESOLVER));
    if !app.controllers.iter().any(|controller| any_body(controller, &asks)) && !outside_controllers(app).any(|e| within(e, &asks)) {
        return None;
    }
    let mut actions: Vec<(String, Vec<&FlatRoute>)> = Vec::new();
    for route in flat {
        let key = format!("{}#{}", crate::lower::routes_to_library::controller_symbol(route.controller.0.as_str()), route.action);
        match actions.iter_mut().find(|(known, _)| *known == key) {
            Some((_, routes)) => routes.push(route),
            None => actions.push((key, vec![route])),
        }
    }
    let names = |path: &str| -> Vec<String> { cut(path).0.into_iter().map(|(_, name, _)| name.to_string()).collect() };
    let filled = |path: &str| {
        let (parts, tail) = cut(path);
        let fill = |(before, name, rest): (&str, &str, bool)| {
            let escape = if rest { "ActionDispatch::Router.escape_path" } else { "ActionView::ViewHelpers.escape_segment" };
            format!("{before}#{{{escape}(values.fetch(\"{name}\", \"\"))}}")
        };
        parts.into_iter().map(fill).collect::<String>() + tail
    };
    let mut arms = String::new();
    for (key, routes) in &actions {
        if !routes.iter().all(|route| by_path_alone(route)) {
            arms.push_str(&format!("  raise \"a route of {key} has a default, a requirement or a dotted group\" if key == \"{key}\"\n"));
            continue;
        }
        arms.push_str(&format!("  if key == \"{key}\"\n"));
        // A default of the request's own route is recalled too, and `recall` holds only what its path gave.
        let read: Vec<String> = routes.iter().flat_map(|route| names(&route.source_path)).collect();
        let recalled = |known: &&(String, Vec<&FlatRoute>)| known.1.iter().any(|route| defaults(route).any(|name| read.iter().any(|p| p == name)));
        let own: Vec<String> = actions.iter().filter(recalled).map(|(known, _)| format!("\"{known}\"")).collect();
        if !own.is_empty() {
            arms.push_str(&format!(
                "    raise \"the request's route has a default for a part of {key}\" if [{}].include?(controller.gsub(\"/\", \"__\") + \"#\" + action)\n",
                own.join(", ")
            ));
        }
        for (at, route) in routes.iter().enumerate() {
            // Once for a path two verbs share, and for all the variants of an optional group.
            if routes[..at].iter().any(|r| r.source_path == route.source_path) {
                continue;
            }
            let mut variants: Vec<&str> =
                routes.iter().filter(|r| r.source_path == route.source_path).map(|r| r.path.as_str()).collect();
            variants.sort_by_key(|path| names(path).len());
            variants.dedup();
            let parts = names(&route.source_path);
            let required = names(variants[0]);
            let supply = |(_, part, rest): (&str, &str, bool)| match rest {
                // A `*rest` is a character at least.
                true => format!("!values.fetch(\"{part}\", \"\").empty? && "),
                false => format!("values.key?(\"{part}\") && "),
            };
            let supplied: String = cut(variants[0]).0.into_iter().map(supply).collect();
            let optional: String =
                parts.iter().filter(|p| !required.contains(p)).map(|p| format!(" + (values.key?(\"{p}\") ? 1 : 0)")).collect();
            let score = format!("{}{optional}", required.len());
            arms.push_str(&format!("    if {supplied}best < {score}\n      best = {score}\n"));
            for path in variants {
                let extras: Vec<String> = names(path).into_iter().filter(|p| !required.contains(p)).collect();
                let condition = extras.last().map(|last| {
                    let present: String = extras.iter().map(|p| format!("!values.fetch(\"{p}\", \"\").empty? && ")).collect();
                    let named: Vec<String> = parts
                        .iter()
                        .skip_while(|p| *p != last)
                        .map(|p| match p == last || required.contains(p) {
                            true => format!("given.key?(\"{p}\")"),
                            false => format!("given.key?(\"{p}\") && (values.key?(\"{p}\") || recall.key?(\"{p}\"))"),
                        })
                        .collect();
                    format!(" if {present}({})", named.join(" || "))
                });
                arms.push_str(&format!("      path = \"{}\"{}\n", filled(path), condition.unwrap_or_default()));
            }
            let parts: Vec<String> = parts.iter().map(|p| format!("\"{p}\"")).collect();
            arms.push_str(&format!("      parts = [{}]\n    end\n", parts.join(", ")));
        }
        arms.push_str("  end\n");
    }
    let source = format!(
        "def self.{RESOLVER}(controller, action, options, recall)\n\
         \x20 given = {{}}\n\
         \x20 options.each {{ |k, v| given[k.to_s] = v }}\n\
         \x20 c = given.key?(\"controller\") ? given.fetch(\"controller\", \"\").to_s : controller\n\
         \x20 named = given.fetch(\"action\", nil)\n\
         \x20 a = named.nil? ? (given.key?(\"controller\") || given.key?(\"action\") ? \"index\" : action) : named.to_s\n\
         \x20 given[\"id\"] = recall.fetch(\"id\", \"\") if c == controller && a == action && recall.key?(\"id\") && !given.key?(\"id\")\n\
         \x20 if c != controller && !c.start_with?(\"/\")\n\
         \x20   c = (controller.split(\"/\").reverse.drop(c.split(\"/\").length).reverse + [c]).join(\"/\")\n\
         \x20 end\n\
         \x20 key = c.delete_prefix(\"/\").gsub(\"::\", \"__\").gsub(\"/\", \"__\") + \"#\" + a\n\
         \x20 values = {{}}\n\
         \x20 recall.each {{ |k, v| values[k] = v unless given.key?(k) }}\n\
         \x20 given.each {{ |k, v| values[k] = ActiveSupport.to_param(v) unless v.nil? }}\n\
         \x20 best = -1\n\
         \x20 path = \"\"\n\
         \x20 parts = []\n\
         {arms}\
         \x20 raise \"no route matches \" + key if best < 0\n\
         \x20 rest = {{}}\n\
         \x20 given.each do |k, v|\n\
         \x20   taken = v.nil? || k == \"controller\" || k == \"action\" || k == \"anchor\" || parts.include?(k)\n\
         \x20   rest[k] = v.is_a?(Hash) || v.is_a?(Array) ? v : values.fetch(k, \"\") unless taken\n\
         \x20 end\n\
         \x20 query = ActiveSupport.to_query(rest)\n\
         \x20 path = path + \"?\" + query unless query.empty?\n\
         \x20 return path if given.fetch(\"anchor\", nil).nil?\n\
         \x20 path + \"#\" + ActionDispatch::Router.escape_path(values.fetch(\"anchor\", \"\")).gsub(\"%3F\", \"?\")\n\
         end\n"
    );
    function(module_path, RESOLVER, &source)
}

/// `RouteHelpers.path_for_options(…)`: the path of options that may name what `path_for_redirect` does not write, and would
/// put in the query.
pub(crate) fn run_resolver(app: &App, module_path: &[Symbol]) -> Option<LibraryFunction> {
    let asks = |e: &Expr| matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == RUN_RESOLVER);
    if !app.controllers.iter().any(|controller| any_body(controller, &asks)) && !outside_controllers(app).any(|e| within(e, &asks)) {
        return None;
    }
    let source = format!(
        "def self.{RUN_RESOLVER}(controller, action, options, recall)\n\
         \x20 given = {{}}\n\
         \x20 options.each do |k, v|\n\
         \x20   name = k.to_s\n\
         \x20   unwritten = [\"host\", \"protocol\", \"port\", \"subdomain\", \"domain\", \"tld_length\", \"trailing_slash\", \"params\", \"script_name\", \"format\"].include?(name)\n\
         \x20   raise ArgumentError, \"url_for of a Hash with \" + name + \": is not supported\" if (unwritten && !v.nil?) || (name == \"only_path\" && !v)\n\
         \x20   given[name] = v unless name == \"only_path\" || unwritten\n\
         \x20 end\n\
         \x20 {RESOLVER}(controller, action, given, recall)\n\
         end\n"
    );
    function(module_path, RUN_RESOLVER, &source)
}

fn function(module_path: &[Symbol], name: &str, source: &str) -> Option<LibraryFunction> {
    let method = crate::runtime_src::parse_methods(source).ok()?.into_iter().next()?;
    let options = Ty::Hash { key: Ty::Untyped.into(), value: Ty::Untyped.into() };
    let recall = Ty::Hash { key: Ty::Str.into(), value: Ty::Str.into() };
    let formals = ["controller", "action", "options", "recall"].map(Symbol::from).into_iter().zip([Ty::Str, Ty::Str, options, recall]);
    Some(LibraryFunction {
        module_path: module_path.to_vec(),
        name: Symbol::from(name),
        unsupported_formals: None,
        has_anonymous_block: false,
        params: method.params.clone(),
        body: method.body,
        signature: Some(crate::lower::typing::fn_sig(formals.collect(), Ty::Str)),
        effects: Default::default(),
        is_async: false,
    })
}
