//! Lower the flattened route table into a `RouteHelpers` LibraryClass
//! with one class method per named route. Bodies are typed
//! `StringInterp` expressions that build the path from the typed
//! `:param` segments — `article_path(id: Integer) -> String` produces
//! `"/articles/#{id}"`. The runtime previously hand-shipped this
//! shape; producing it from `app.routes` keeps it in sync with
//! `config/routes.rb` and removes the per-app stub.
//!
//! Self-describing IR: each path-param is typed (`Int` for `id`-shape
//! params, `Str` otherwise) and each method's signature is recorded
//! up front. The TS emitter renders these as `static` methods returning
//! `string`; downstream targets get the same shape.
//!
//! Module-shaped (no inheritance, no instance state) so it emits the
//! same way under every target's class-vs-module distinction.

pub mod direct;

use crate::App;
use crate::dialect::{HttpMethod, LibraryFunction, Param};
use crate::effect::EffectSet;
use crate::expr::{ArrayStyle, Expr, ExprNode, InterpPart, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::lower::routes::{flatten_routes, flatten_routes_for_helpers, FlatRoute};
use crate::lower::typing::{fn_sig, lit_str, lit_sym, with_ty};
use crate::span::Span;
use crate::ty::{FnTy, Ty};

/// Build the `Routes` dispatch module — `RouteTable.table -> Array<Route>`
/// (one `Route` instance per concrete `(verb, pattern, controller,
/// action)`) and `RouteTable.root -> Route` (the shorthand `root "c#a"`
/// route, when present). Empty when `app.routes` has no entries.
///
/// Each entry is `ActionDispatch::Router::Route.new(...)` — a typed
/// class with `verb`/`pattern`/`controller`/`action` accessors —
/// rather than a `Hash[Symbol, untyped]`. Strict-typed targets (Rust,
/// Crystal) get a real per-field type at every access; permissive
/// targets (TS, Ruby) keep working without runtime change.
///
/// Separate from `RouteHelpers` (URL-helper functions like
/// `article_path(id)`) because the two artifacts serve different
/// consumers: helpers are called from view + controller bodies,
/// dispatch is read at startup by the HTTP router.
pub fn lower_routes_to_dispatch_functions(app: &App) -> Vec<LibraryFunction> {
    dispatch_functions(app, flatten_routes(app).into_iter().map(|r| (r, None)).collect(), false)
}

/// `lower_routes_to_dispatch_functions` for the Ruby-family router, which asks a guarded route's
/// request constraints once its path matches: each route carries the index of its constraints in
/// `RouteTable.guard_allows`, which the dispatcher calls before taking it.
pub fn lower_routes_to_guarded_dispatch_functions(app: &App) -> Vec<LibraryFunction> {
    lower_routes_to_guarded_dispatch_functions_for(app, false)
}

pub fn lower_routes_to_guarded_dispatch_functions_for(
    app: &App,
    include_rack_endpoints: bool,
) -> Vec<LibraryFunction> {
    let mut chains: Vec<Vec<usize>> = Vec::new();
    let routes = crate::lower::routes::flatten_routes_asking_guards_with(app, include_rack_endpoints)
        .into_iter()
        .map(|(route, guards)| {
            if guards.is_empty() {
                return (route, None);
            }
            let at = chains.iter().position(|c| *c == guards).unwrap_or_else(|| {
                chains.push(guards);
                chains.len() - 1
            });
            (route, Some(at))
        })
        .collect();
    let mut out = dispatch_functions(app, routes, true);
    out.push(guard_allows_function(&chains));
    out.push(match_asking_function());
    out
}

/// `RouteTable.match_asking(verb, path, table, request)`: `Router.match`, past every route whose
/// constraints refuse the request, as Rails' router goes on to the next route.
///
/// ```ruby
/// matched = ActionDispatch::Router.match_from(verb, path, table, 0)
/// while !matched.nil? && matched.guard >= 0 && !RouteTable.guard_allows(matched.guard, request)
///   matched = ActionDispatch::Router.match_from(verb, path, table, matched.index + 1)
/// end
/// matched
/// ```
fn match_asking_function() -> LibraryFunction {
    let syn = |node: ExprNode, ty: Ty| with_ty(Expr::new(Span::synthetic(), node), ty);
    let string = Ty::Str;
    let route_ty = Ty::Class { id: ClassId(Symbol::from("ActionDispatch::Router::Route")), args: vec![].into() };
    let table_ty = Ty::Array { elem: std::sync::Arc::new(route_ty) };
    let request_ty = Ty::Class { id: ClassId(Symbol::from("ActionDispatch::Request")), args: vec![].into() };
    let result_ty = Ty::Class { id: ClassId(Symbol::from("ActionDispatch::Router::MatchResult")), args: vec![].into() };
    let maybe_result = Ty::Union { variants: vec![result_ty, Ty::Nil].into() };
    let var = |name: &str, ty: &Ty| syn(ExprNode::Var { id: VarId(0), name: Symbol::from(name) }, ty.clone());
    let send = |recv: Option<Expr>, method: &str, args: Vec<Expr>, ty: Ty| {
        syn(ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true }, ty)
    };
    let int = |value: i64| syn(ExprNode::Lit { value: Literal::Int { value } }, Ty::Int);
    let matched = || var("matched", &maybe_result);
    let match_from = |start: Expr| {
        send(
            Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActionDispatch"), Symbol::from("Router")] })),
            "match_from",
            vec![var("verb", &string), var("path", &string), var("table", &table_ty), start],
            maybe_result.clone(),
        )
    };
    let assign = |value: Expr| syn(ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: Symbol::from("matched") }, value }, maybe_result.clone());
    let and = |left: Expr, right: Expr| syn(ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: crate::expr::BoolOpSurface::Symbol, left, right }, Ty::Bool);
    let not = |e: Expr| send(Some(e), "!", vec![], Ty::Bool);
    let guard = || send(Some(matched()), "guard", vec![], Ty::Int);
    let cond = and(
        and(not(send(Some(matched()), "nil?", vec![], Ty::Bool)), send(Some(guard()), ">=", vec![int(0)], Ty::Bool)),
        not(send(
            Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("RouteTable")] })),
            "guard_allows",
            vec![guard(), var("request", &request_ty)],
            Ty::Bool,
        )),
    );
    let next = assign(match_from(send(Some(send(Some(matched()), "index", vec![], Ty::Int)), "+", vec![int(1)], Ty::Int)));
    let body = syn(
        ExprNode::Seq {
            exprs: vec![
                assign(match_from(int(0))),
                syn(ExprNode::While { cond, body: next, until_form: false }, Ty::Nil),
                matched(),
            ],
        },
        maybe_result.clone(),
    );
    LibraryFunction {
        module_path: vec![Symbol::from("RouteTable")],
        name: Symbol::from("match_asking"),
        params: ["verb", "path", "table", "request"].into_iter().map(|n| Param::positional(Symbol::from(n))).collect(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: Some(fn_sig(
            vec![
                (Symbol::from("verb"), string.clone()),
                (Symbol::from("path"), string),
                (Symbol::from("table"), table_ty),
                (Symbol::from("request"), request_ty),
            ],
            maybe_result,
        )),
        effects: EffectSet::default(),
        is_async: false,
    }
}

/// `RouteTable.guard_allows(chain, request)`: whether every constraint of a route's chain admits the request.
fn guard_allows_function(chains: &[Vec<usize>]) -> LibraryFunction {
    let request_ty = Ty::Class { id: ClassId(Symbol::from("ActionDispatch::Request")), args: vec![].into() };
    let var = |name: &str, ty: Ty| with_ty(Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) }), ty);
    let lit_bool = |value: bool| with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } }), Ty::Bool);
    let ask = |index: usize| {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from(crate::lower::route_guards::GUARD_CLASS)] })),
                    method: Symbol::from(format!("guard_{index}")),
                    args: vec![var("request", request_ty.clone())],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Bool,
        )
    };
    // Each chain's test in turn, `true` past the last: a route with no chain never asks.
    let body = chains.iter().enumerate().rev().fold(lit_bool(true), |rest, (at, chain)| {
        let all = chain.iter().map(|&i| ask(i)).reduce(|left, right| {
            with_ty(
                Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: crate::expr::BoolOpSurface::Symbol, left, right }),
                Ty::Bool,
            )
        }).expect("a chain names one constraint at least");
        let cond = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var("chain", Ty::Int)),
                    method: Symbol::from("=="),
                    args: vec![with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: at as i64 } }), Ty::Int)],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: all, else_branch: rest }), Ty::Bool)
    });
    LibraryFunction {
        module_path: vec![Symbol::from("RouteTable")],
        name: Symbol::from("guard_allows"),
        params: vec![Param::positional(Symbol::from("chain")), Param::positional(Symbol::from("request"))],
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: Some(fn_sig(vec![(Symbol::from("chain"), Ty::Int), (Symbol::from("request"), request_ty)], Ty::Bool)),
        effects: EffectSet::default(),
        is_async: false,
    }
}

/// Apply typed request defaults after body/query/captures have been merged. Captures always win.
fn route_defaults_function(defaults: &[Vec<(String, Literal)>]) -> LibraryFunction {
    let expr = |node| Expr::new(Span::synthetic(), node);
    let var = |name: &str| expr(ExprNode::Var { id: VarId(0), name: Symbol::from(name) });
    let nil = || with_ty(expr(ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
    let send = |recv, method: &str, args| with_ty(expr(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true }), Ty::Bool);
    let body = defaults.iter().enumerate().rev().fold(nil(), |rest, (index, values)| {
        let mut assignments: Vec<_> = values.iter().map(|(key, value)| {
            let captured = send(var("captures"), "key?", vec![lit_str(key.clone())]);
            let assign = expr(ExprNode::Assign { target: crate::expr::LValue::Index { recv: var("params"), index: lit_str(key.clone()) }, value: expr(ExprNode::Lit { value: value.clone() }) });
            expr(ExprNode::If { cond: captured, then_branch: nil(), else_branch: assign })
        }).collect();
        assignments.push(nil());
        let cond = send(var("n"), "==", vec![crate::lower::typing::lit_int(index as i64)]);
        expr(ExprNode::If { cond, then_branch: expr(ExprNode::Seq { exprs: assignments }), else_branch: rest })
    });
    let hash = |value| Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(value) };
    LibraryFunction {
        module_path: vec![Symbol::from("RouteTable")], name: Symbol::from("route_defaults"),
        params: ["n", "params", "captures"].into_iter().map(|name| Param::positional(Symbol::from(name))).collect(),
        unsupported_formals: None, has_anonymous_block: false, body,
        signature: Some(fn_sig(vec![(Symbol::from("n"), Ty::Int), (Symbol::from("params"), hash(Ty::Untyped)), (Symbol::from("captures"), hash(Ty::Str))], Ty::Nil)),
        effects: EffectSet::default(), is_async: false,
    }
}

fn dispatch_functions(app: &App, flat: Vec<(FlatRoute, Option<usize>)>, asks_guards: bool) -> Vec<LibraryFunction> {
    let mounts = super::rack_mounts::mounts(app);
    // Not for the Ruby-family router: its main.rb and test helper call `table` and `route_defaults` with no route too.
    if flat.is_empty() && mounts.is_empty() && !asks_guards {
        return Vec::new();
    }
    let mut defaults = Vec::new();
    if asks_guards {
        for (route, _) in &flat {
            let values: Vec<_> = route.request_defaults.iter().map(|(k, v, _)| (k.clone(), v.clone())).collect();
            if !values.is_empty() && !defaults.contains(&values) { defaults.push(values); }
        }
    }
    let module_path = vec![Symbol::from("RouteTable")];
    // The first route on path "/" (the `root`, when the app has one)
    // goes to `RouteTable.root`, every other route to `RouteTable.table`.
    // Callers combine them at use site (`[RouteTable.root] +
    // RouteTable.table`). Only the first: Rails matches on verb AND
    // path, so a `match "/", via: %i[post delete]` beside a `root` (or
    // the second verb of that `match`) is a route of its own, and it
    // stays in the table in declaration order.
    let root_index = flat.iter().position(|(r, _)| r.path == "/");
    let root_routes: Vec<&(FlatRoute, Option<usize>)> = root_index.map(|i| &flat[i]).into_iter().collect();
    let table_routes: Vec<&(FlatRoute, Option<usize>)> =
        flat.iter().enumerate().filter(|(i, _)| Some(*i) != root_index).map(|(_, r)| r).collect();

    let route_class_id = ClassId(Symbol::from("ActionDispatch::Router::Route"));
    let route_ty = Ty::Class {
        id: route_class_id.clone(),
        args: vec![].into(),
    };

    let mut out: Vec<LibraryFunction> = Vec::new();
    if asks_guards { out.push(route_defaults_function(&defaults)); }

    let table_body = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Array {
                elements: table_routes
                    .iter()
                    .map(|(r, chain)| build_route_new(r, *chain, asks_guards, &defaults, &route_class_id, &route_ty))
                    .collect(),
                style: ArrayStyle::Brackets,
            },
        ),
        Ty::Array { elem: std::sync::Arc::new(route_ty.clone()) },
    );
    out.push(LibraryFunction {
        module_path: module_path.clone(),
        name: Symbol::from("table"),
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body: table_body,
        signature: Some(fn_sig(
            vec![],
            Ty::Array { elem: std::sync::Arc::new(route_ty.clone()) },
        )),
        effects: EffectSet::default(),
        is_async: false,
    });

    if let Some((r, chain)) = root_routes.first() {
        let root_body = build_route_new(r, *chain, asks_guards, &defaults, &route_class_id, &route_ty);
        // Where the root was declared among the table's routes: route
        // generation (the test helper's `assert_generates`) breaks a
        // tie by declaration order, so `root "articles#index"` declared
        // first generates "/" for articles#index, as in Rails.
        let position = root_index.unwrap_or(table_routes.len()) as i64;
        out.push(LibraryFunction {
            module_path: module_path.clone(),
            name: Symbol::from("root_position"),
            params: Vec::new(),
            unsupported_formals: None,
            has_anonymous_block: false,
            body: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: position } }), Ty::Int),
            signature: Some(fn_sig(vec![], Ty::Int)),
            effects: EffectSet::default(),
            is_async: false,
        });
        out.push(LibraryFunction {
            module_path: module_path.clone(),
            name: Symbol::from("root"),
            params: Vec::new(),
            unsupported_formals: None,
            has_anonymous_block: false,
            body: root_body,
            signature: Some(fn_sig(vec![], route_ty.clone())),
            effects: EffectSet::default(),
            is_async: false,
        });
    }

    if !mounts.is_empty() {
        for (index, mount) in mounts.iter().enumerate() {
            out.push(rack_route_array(
                &format!("rack_routes_before_{index}"), mount.preceding.iter(),
                &route_class_id, &route_ty, &defaults,
            ));
        }
        out.push(rack_route_array(
            "rack_head_routes", flat.iter().map(|(route, _)| route).filter(|route| route.method == HttpMethod::Head),
            &route_class_id, &route_ty, &defaults,
        ));
    }
    out
}

/// Reuse the controller route constructor, including all its requirements.
fn rack_route_array<'a>(
    name: &str, routes: impl Iterator<Item = &'a FlatRoute>,
    class: &ClassId, route_ty: &Ty, defaults: &[Vec<(String, Literal)>],
) -> LibraryFunction {
    let ty = Ty::Array { elem: std::sync::Arc::new(route_ty.clone()) };
    LibraryFunction {
        module_path: vec![Symbol::from("RouteTable")], name: Symbol::from(name),
        params: Vec::new(), unsupported_formals: None, has_anonymous_block: false,
        body: with_ty(Expr::new(Span::synthetic(), ExprNode::Array {
            elements: routes.map(|route| build_route_new(route, None, false, defaults, class, route_ty)).collect(),
            style: ArrayStyle::Brackets,
        }), ty.clone()),
        signature: Some(fn_sig(vec![], ty)), effects: EffectSet::default(), is_async: false,
    }
}

/// Build `ActionDispatch::Router::Route.new("GET", "/x", :articles,
/// :index)`. Per-field types are baked into the Route class definition
/// in `runtime/ruby/action_dispatch/router.rb` (and its RBS sidecar),
/// so strict-typed targets resolve each accessor against its declared
/// type rather than an untyped value channel. Positional (not kwarg)
/// args — per-target emitters convert kwarg-style def to positional
/// pub fn but don't unpack kwarg-style call sites; matches the
/// positional `initialize` signature.
fn build_route_new(r: &FlatRoute, chain: Option<usize>, asks_guards: bool, defaults: &[Vec<(String, Literal)>], class_id: &ClassId, route_ty: &Ty) -> Expr {
    let verb_str = match r.method {
        HttpMethod::Get => "GET",
        HttpMethod::Post => "POST",
        HttpMethod::Put => "PUT",
        HttpMethod::Patch => "PATCH",
        HttpMethod::Delete => "DELETE",
        HttpMethod::Head => "HEAD",
        HttpMethod::Options => "OPTIONS",
        HttpMethod::Any => "ANY",
    };
    let controller_sym = controller_symbol(r.controller.0.as_str());
    let mut args = vec![
        lit_str(verb_str.to_string()),
        lit_str(crate::lower::segment_pattern::dispatch_path(&r.path, &r.seg_patterns)),
        lit_sym(Symbol::from(controller_sym)),
        lit_sym(r.action.clone()),
    ];
    // Route-forced format rides as the optional 5th positional
    // (`Route.new(..., :rss)`); format-free routes stay 4-arg so
    // existing route tables emit byte-identical.
    if let Some(fmt) = &r.format {
        args.push(lit_sym(fmt.clone()));
    }
    // Digit-constrained params ride as the optional 6th positional, a
    // single space-joined string (`Route.new(..., nil, "id")`) — the
    // router rejects candidate segments that aren't all digits (Roda
    // `Integer` matcher, Rails digit-class `constraints:`). A scalar
    // `String` (not `Array[String]`) keeps the optional tail one type
    // across strict/AOT targets; constraint-free routes keep their
    // 4-/5-arg shape.
    let seg_constraints = crate::lower::segment_pattern::encode_route_constraints(&r.seg_patterns);
    if !r.int_params.is_empty() || !seg_constraints.is_empty() {
        if r.format.is_none() {
            let mut nil = Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Nil },
            );
            nil.ty = Some(Ty::Nil);
            args.push(nil);
        }
        args.push(lit_str(r.int_params.join(" ")));
    }
    // Segment-pattern requirements (anything beyond the digit class —
    // `constraints(slug: %r{[^@/.]+})`, compiled by `segment_pattern`
    // into a portable, backtrack-free encoding) ride the optional 7th
    // positional as ONE combined string, the same reason `int_params`
    // stays a scalar rather than an array: a `nil`-or-`[]` optional
    // tail collapses to `Any?`/a bare variadic on several strict
    // targets. Routes with no such requirement keep their existing
    // 4-/5-/6-arg shape, so unconstrained apps emit byte-identical.
    if !seg_constraints.is_empty() {
        args.push(lit_str(seg_constraints));
    }
    // A guarded route's chain rides the optional 8th positional (`RouteTable.guard_allows`).
    if let Some(chain) = chain.filter(|_| asks_guards) {
        let nil = || {
            let mut nil = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
            nil.ty = Some(Ty::Nil);
            nil
        };
        match args.len() {
            4 => args.extend([nil(), lit_str(String::new()), lit_str(String::new())]),
            5 => args.extend([lit_str(String::new()), lit_str(String::new())]),
            6 => args.push(lit_str(String::new())),
            _ => {}
        }
        args.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: chain as i64 } }), Ty::Int));
    }
    let values: Vec<_> = r.request_defaults.iter().map(|(k, v, _)| (k.clone(), v.clone())).collect();
    if let Some(index) = defaults.iter().position(|set| *set == values) {
        if args.len() == 4 { args.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil)); }
        while args.len() < 7 { args.push(lit_str(String::new())); }
        if args.len() == 7 { args.push(crate::lower::typing::lit_int(-1)); }
        args.push(crate::lower::typing::lit_int(index as i64));
    }
    let class_path: Vec<Symbol> = class_id
        .0
        .as_str()
        .split("::")
        .map(Symbol::from)
        .collect();
    let recv = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: class_path },
    );
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from("new"),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        route_ty.clone(),
    )
}

/// `ArticlesController` → `articles` (the controller-symbol form
/// the spinel router uses). Mirrors the existing per-target convention.
/// Namespaced controllers flatten with a double underscore
/// (`Mod::ActivitiesController` → `mod__activities`) — a plain-ident
/// symbol every target's symbol literal can carry (`:mod::activities`
/// parses as scope resolution, not a symbol, under Ruby).
// Not a single underscore: lobsters' `Mod::MailsController` and top-level `ModMailsController` both flattened to `mod_mails`, and /mod/mails/* dispatched to the wrong one.
pub(crate) fn controller_symbol(class_name: &str) -> String {
    let base = class_name.strip_suffix("Controller").unwrap_or(class_name);
    crate::naming::underscore(base).replace('/', "__")
}

/// Build the `RouteHelpers` module from `app.routes` as a list of
/// `LibraryFunction`s, one per named route. Empty when the app has
/// no routes.
pub fn lower_routes_to_library_functions(app: &App) -> Vec<LibraryFunction> {
    let mut funcs = lower_route_helpers(app, HelperForm::STRICT);
    refuse_empty_segments(&mut funcs, app);
    funcs
}

/// The strict targets: a helper that takes its segments alone hands a String one to
/// `ViewHelpers.escape_required_segment`, which raises for `""` as Rails' router does.
fn refuse_empty_segments(funcs: &mut [LibraryFunction], app: &App) {
    fn rewrite(e: &mut Expr, required: &[&str], controller: &str, action: &str) {
        e.node.for_each_child_mut(&mut |c| rewrite(c, required, controller, action));
        let ExprNode::Send { method, args, .. } = &mut *e.node else { return };
        let ("escape_segment", [text]) = (method.as_str(), args.as_slice()) else { return };
        let ExprNode::Send { recv: Some(var), .. } = &*text.node else { return };
        let ExprNode::Var { name, .. } = &*var.node else { return };
        if !required.contains(&name.as_str()) {
            return;
        }
        let words = [controller, action, name.as_str()].map(|w| lit_str(w.to_string()));
        args.extend(words);
        *method = Symbol::from("escape_required_segment");
    }
    let mut targets: crate::det::HashMap<String, (String, String)> = Default::default();
    for route in flatten_routes_for_helpers(app).iter().filter(|r| r.named) {
        let controller = route.controller.0.as_str();
        let controller = crate::naming::underscore(controller.strip_suffix("Controller").unwrap_or(controller));
        targets.entry(format!("{}_path", route.as_name)).or_insert_with(|| (controller, route.action.as_str().to_string()));
    }
    for helper in &app.routes.direct_helpers {
        targets.remove(&format!("{}_path", helper.name.as_str()));
    }
    for f in funcs {
        // Not one that takes options (nor a format variant, which has no route of its own here): with any given, Rails builds the empty segment.
        if f.params.iter().any(|p| p.default.is_some() || p.keyword || p.rest) {
            continue;
        }
        let Some((controller, action)) = targets.get(f.name.as_str()) else { continue };
        let names: Vec<Symbol> = f.params.iter().map(|p| p.name.clone()).collect();
        let required: Vec<&str> = names.iter().map(|n| n.as_str()).collect();
        rewrite(&mut f.body, &required, controller, action);
    }
}

/// [`lower_routes_to_library_functions`] for the Ruby family. Every
/// target's controllers send a record of any model with its own `to_param`
/// that `to_param`, a namespaced or multiword one's included, so the `:id`
/// segment of every route naming that model takes a String.
pub fn lower_ruby_family_route_helpers(app: &App) -> Vec<LibraryFunction> {
    lower_route_helpers(app, HelperForm::STRICT)
}

/// CRuby/JRuby variant: renders mixed/dynamic scalar-or-Array/Hash query keys
/// via `ActionView::ViewHelpers.to_query_value` (omitting empty containers) and
/// accepts arbitrary extra keyword query options (`**__rh_extra`) matching Rails.
pub fn lower_cruby_route_helpers(app: &App) -> Vec<LibraryFunction> {
    lower_route_helpers(app, HelperForm { cruby: true, ..HelperForm::STRICT })
}

/// [`lower_routes_to_library_functions`] for the Rust emit.
pub fn lower_rust_route_helpers(app: &App) -> Vec<LibraryFunction> {
    let mut funcs = lower_route_helpers(app, HelperForm { boxed_for: Some("rust"), ..HelperForm::STRICT });
    refuse_empty_segments(&mut funcs, app);
    funcs
}

/// [`lower_routes_to_library_functions`] for the TypeScript emit.
pub fn lower_typescript_route_helpers(app: &App) -> Vec<LibraryFunction> {
    let form = HelperForm { boxed_for: Some("typescript"), generated: false, ..HelperForm::STRICT };
    let mut funcs = lower_route_helpers(app, form);
    refuse_empty_segments(&mut funcs, app);
    funcs
}

#[derive(Clone, Copy)]
struct HelperForm {
    /// With `App::generated_route_helpers`.
    generated: bool,
    /// The target whose Array options hold untyped elements: the key's name alone would type `ids` Integer.
    boxed_for: Option<&'static str>,
    cruby: bool,
}

impl HelperForm {
    const STRICT: Self = Self { generated: true, boxed_for: None, cruby: false };
}

fn lower_route_helpers(app: &App, form: HelperForm) -> Vec<LibraryFunction> {
    let flat = flatten_routes_for_helpers(app);
    if flat.is_empty() {
        return Vec::new();
    }
    let module_path = vec![Symbol::from("RouteHelpers")];
    // Dedupe: multiple HTTP verbs on the same path collapse to a
    // single helper (`articles` for both index/create — same URL).
    // First-occurrence wins; the as_name + path are identical so the
    // function body is the same.
    // From the `direct` helpers: ingest keeps one only when it is drawn after the route of its name, which then has no helper (#1585).
    let mut seen: crate::det::HashSet<String> = app.routes.direct_helpers.iter().map(|h| format!("{}_path", h.name.as_str())).collect();
    let mut funcs: Vec<LibraryFunction> = Vec::new();
    // Helper name -> (every segment name it can take, how many
    // positionals the GENERATED helper requires). The query survey
    // needs both: to tell an option naming a SEGMENT from a query
    // param, and to ignore a call that doesn't fill the segments.
    //
    // Segments UNION across same-named routes and `required` is
    // first-wins, because `flatten_routes` expands a Rails optional
    // group into several routes that share one helper — lobsters'
    // `get "/mod/notes(/:period)"` yields one route with `period` and
    // one without, and the generated helper is the FIRST (`seen` below).
    // Taking the last one's segments instead made `period` look like a
    // query param and emitted `mod_notes_path(period = nil, period:
    // nil)` — a duplicate parameter name.
    let mut helper_shape: crate::det::HashMap<String, (Vec<String>, usize)> =
        Default::default();
    for r in flat.iter().filter(|r| r.named) {
        // Both spellings: `_url` is the same helper with the host in
        // front (the view/controller lowering rewrites it to `"http://…"
        // + <name>_path(…)`), and campfire calls `new_session_url(
        // email_address: …)`. That rewrite happens after this survey, so
        // a `_url`-only key would be missed — register the alias and
        // record its demand against the `_path` helper that is generated.
        for suffix in ["_path", "_url"] {
            let entry = helper_shape
                .entry(format!("{}{suffix}", r.as_name))
                .or_insert_with(|| (Vec::new(), r.required_params.min(r.path_params.len())));
            for p in &r.path_params {
                if !entry.0.iter().any(|s| s == p.as_str()) {
                    entry.0.push(p.to_string());
                }
            }
        }
    }
    // Format variants are registered in the survey BEFORE it runs, and
    // that ordering is load-bearing: `route_format_suffix` has already
    // renamed `x_path(bot_key: k, format: :json)` to
    // `x_json_path(bot_key: k)`, so a survey keyed on the BASE name no
    // longer sees that call at all. A helper whose only call site
    // carried a format then lost its query keys and the variant was
    // generated without them (`unknown keyword: :bot_key`). Registering
    // the variant under its own name collects them against the variant,
    // where they belong.
    let declared: crate::det::HashSet<String> =
        flat.iter().filter(|r| r.named).map(|r| format!("{}_path", r.as_name)).collect();
    let variants = format_variant_demand(app, &declared);
    for (name, (as_name, _)) in &variants {
        let base = helper_shape.get(&format!("{as_name}_path")).cloned();
        if let Some(shape) = base {
            let stem = name.strip_suffix("_path").unwrap_or(name);
            for suffix in ["_path", "_url"] {
                helper_shape.entry(format!("{stem}{suffix}")).or_insert_with(|| shape.clone());
            }
        }
    }
    let query_keys = query_param_demand(app, &helper_shape);
    if let Some(target) = form.boxed_for {
        report_unrendered_containers(app, &helper_shape, &query_keys, target);
    }
    let string_segments = string_segment_demand(app, &helper_shape);
    for route in &flat {
        // Unnamed dynamic routes (`get "/comments/page/:page"`, no `as:`)
        // get no helper in Rails — their action-name fallback would
        // shadow a real static route's helper under first-wins dedupe
        // (`comments_path` for `/replies/comments/page/:page` hiding
        // `/comments`).
        if !route.named {
            continue;
        }
        let helper = format!("{}_path", route.as_name);
        if !seen.insert(helper.clone()) {
            continue;
        }
        funcs.push(build_helper_function(
            &module_path,
            &helper,
            route,
            app,
            query_keys.get(&helper).map(|v| v.as_slice()).unwrap_or(&[]),
            string_segments.get(&helper),
            None,
            form,
        ));
    }
    // Format variants — one function per (route, format) a call site
    // actually asked for. See `format_variant_demand`.
    for (name, (as_name, ext)) in &variants {
        let Some(route) = flat.iter().find(|r| r.named && &r.as_name == as_name) else {
            continue;
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        funcs.push(build_helper_function(
            &module_path,
            name,
            route,
            app,
            query_keys.get(name).map(|v| v.as_slice()).unwrap_or(&[]),
            string_segments.get(name),
            Some(ext),
            form,
        ));
    }
    // Hash-form `url_for` resolvers ride along here rather than at each
    // target's call site: every emitter that wants route helpers wants
    // these too, and a per-target wiring is nine places to forget one.
    funcs.extend(lower_url_option_helpers(app));
    funcs.extend(lower_dynamic_url_helper(app, &module_path, &flat));
    funcs.extend(crate::lower::controller_to_library::redirect_url_options::resolver(app, &module_path, &flat));
    funcs.extend(crate::lower::controller_to_library::redirect_url_options::run_resolver(app, &module_path));
    // `direct :name do … end` helpers — not routes, so they never reach
    // `flat`; they ride here because they live in the same module and
    // their `route_for` bodies need the flattened table to resolve.
    // A `route_for` argument meets its target's signature the way any
    // other call site does, so the generated helpers' parameter types go
    // with it.
    let helper_params: crate::det::HashMap<String, Vec<Ty>> = funcs
        .iter()
        .filter_map(|f| match &f.signature {
            Some(Ty::Fn(fn_ty)) => Some((f.name.as_str().to_string(), fn_ty.params.iter().map(|p| (*p.ty).clone()).collect())),
            _ => None,
        })
        .collect();
    funcs.extend(direct::lower_direct_helpers(&module_path, app, &flat, &helper_params));
    // The `**hash` half of the query string. `query_keys` above covers
    // every key a call site NAMES; a call site that splats a runtime
    // Hash names none, and there is nothing static to read them off —
    // campfire's bot pagination is
    // `room_bot_messages_url(@room, params[:bot_key], **next_page)`
    // where `next_page` is `{after: id}` on one branch and
    // `{before: id}` on the other. So the keys are rendered at run
    // time instead, by the one function below, and the call site is
    // split into `<helper>(segments…) + RouteHelpers.query_suffix(h)`
    // (`controller_to_library::rewrites::rewrite_route_helpers`).
    //
    // DEMAND-GATED, like the format variants above: an app with no such
    // call site emits no such function, which matters because its
    // parameter is a `Hash[Symbol, untyped]` — the one shape
    // `feedback_types_are_performance` says to keep out of a tree that
    // does not need it.
    if app_splats_into_a_route_helper(app)
        || app_merges_into_url_options(app)
        || view_splits_optional_route_query_hash(app, &funcs)
        || (form.generated && !app.generated_route_helpers.is_empty())
    {
        funcs.push(build_query_suffix_helper(&module_path, form.generated));
    }
    for m in app.generated_route_helpers.iter().filter(|_| form.generated) {
        funcs.push(LibraryFunction {
            module_path: module_path.clone(),
            name: m.name.clone(),
            params: m.params.to_vec(),
            unsupported_formals: None,
            has_anonymous_block: false,
            body: m.body.clone(),
            signature: None,
            effects: EffectSet::default(),
            is_async: false,
        });
    }
    // These bodies carry APP source (a `direct` block's expressions —
    // campfire's `v: Current.account&.updated_at&.to_fs(:number)`), but
    // they are synthesized HERE, after the post-analyze hook has already
    // walked every body it owns. So the Time grounding has to be applied
    // to them on the way out; otherwise the one place `to_fs` is emitted
    // by us, rather than written by the app, is the one place it never
    // gets lowered.
    for f in &mut funcs {
        crate::lower::time_current::rewrite_time_current(&mut f.body, &crate::lower::time_current::TimeFormats::of(app), false);
    }
    funcs
}

#[derive(Clone, Default)]
struct GuardedRoute {
    controller: String,
    action: String,
    segments: crate::det::HashSet<String>,
    /// Not every segment: Rails refuses an empty text whatever the options only for a glob and a constrained one.
    required_values: crate::det::HashSet<String>,
    format: Option<String>,
}

/// Not read off the value: a number or a boolean reaches the helper as its text.
fn bare_text_options(app: &App) -> crate::det::HashSet<(Symbol, Symbol)> {
    fn walk(e: &Expr, seen: &mut crate::det::HashMap<(Symbol, Symbol), bool>) {
        if let ExprNode::Send { method, args, .. } = &*e.node
            && let Some(stem) = method.as_str().strip_suffix("_path").or_else(|| method.as_str().strip_suffix("_url"))
            && let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node)
        {
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
                if matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }) {
                    continue;
                }
                let bare = crate::lower::controller_to_library::rewrites::scalar_value(v).is_some();
                *seen.entry((Symbol::from(format!("{stem}_path")), key.clone())).or_insert(true) &= bare;
            }
        }
        e.node.for_each_child(&mut |c| walk(c, seen));
    }
    let mut seen = Default::default();
    for_each_route_call_site(app, &mut |e| walk(e, &mut seen));
    seen.into_iter().filter_map(|(at, bare)| bare.then_some(at)).collect()
}

/// Ruby family: each generated path helper raises
/// `ActionController::UrlGenerationError` when a required segment is nil
/// or empty, as Rails' router does, instead of building
/// "/articles//comments" (roundhouse#1475). The guard is
///
/// ```ruby
/// raise ActionController::UrlGenerationError.missing_segments(
///   "comments", "create", ["article_id"], [article_id]) if article_id.to_s.empty?
/// ```
///
/// with one `to_s.empty?` per required positional segment (`nil.to_s` is
/// `""`). A call that passes an option raises `unmatched_constraints`
/// instead, for a nil segment only (roundhouse#1498). Optional segments
/// keep their `nil` default. A format variant (`article_comments_json_path`)
/// takes its base route's guard. The strict targets' helpers take typed
/// segments, so a nil can't reach them.
pub fn guard_required_segments(funcs: &mut [LibraryFunction], app: &App, cruby: bool) {
    let mut targets: crate::det::HashMap<String, GuardedRoute> = Default::default();
    for route in flatten_routes_for_helpers(app).iter().filter(|r| r.named) {
        let controller = route.controller.0.as_str();
        let controller = crate::naming::underscore(controller.strip_suffix("Controller").unwrap_or(controller));
        let target = targets.entry(format!("{}_path", route.as_name)).or_insert_with(|| GuardedRoute {
            controller,
            action: route.action.as_str().to_string(),
            ..Default::default()
        });
        target.segments.extend(route.path_params.iter().cloned());
        target.required_values.extend(route.path.split('/').filter_map(|s| s.strip_prefix('*')).map(str::to_string));
        target.required_values.extend(route.int_params.iter().cloned());
        target.required_values.extend(route.constraints.iter().map(|(name, _)| name.clone()));
    }
    // A format variant is built from its base route, so it takes the same
    // guard (CodeRabbit on #1491).
    let declared: crate::det::HashSet<String> = targets.keys().cloned().collect();
    for (name, (as_name, format)) in format_variant_demand(app, &declared) {
        if let Some(target) = targets.get(&format!("{as_name}_path")).cloned() {
            targets.entry(name).or_insert(GuardedRoute { format: Some(format), ..target });
        }
    }
    let bare_options = bare_text_options(app);
    // A `direct` helper of the same name is the app's own, defined after
    // the generated ones, so it's the one Ruby calls: never guarded.
    for helper in &app.routes.direct_helpers {
        for suffix in ["path", "url"] {
            targets.remove(&format!("{}_{suffix}", helper.name.as_str()));
        }
    }
    let span = Span::synthetic();
    for f in funcs.iter_mut() {
        if f.module_path.last().map(|s| s.as_str()) != Some("RouteHelpers") {
            continue;
        }
        let Some(target) = targets.get(f.name.as_str()) else { continue };
        let (controller, action) = (&target.controller, &target.action);
        let param_tys: Vec<Ty> = match &f.signature {
            Some(Ty::Fn(fn_ty)) => fn_ty.params.iter().map(|p| (*p.ty).clone()).collect(),
            _ => Vec::new(),
        };
        let has_kw_extra = f.params.iter().any(|p| p.keyword && p.rest && p.name.as_str() == "__rh_extra");
        let has_pos_extra = f.params.iter().any(|p| !p.keyword && !p.rest && p.name.as_str() == "__rh_extra");
        let has_extra = has_kw_extra || has_pos_extra;
        let positional_segs: Vec<(usize, Symbol, Ty, bool)> = f
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.keyword && !p.rest && p.name.as_str() != "__rh_extra")
            .map(|(i, p)| {
                let is_required = p.default.is_none();
                (i, p.name.clone(), param_tys.get(i).cloned().unwrap_or(Ty::Untyped), is_required)
            })
            .collect();
        let required: Vec<(Symbol, Ty)> = positional_segs
            .iter()
            .filter(|(_, _, _, is_req)| *is_req)
            .map(|(_, name, ty, _)| (name.clone(), ty.clone()))
            .collect();
        if required.is_empty() && !(cruby && has_extra && !positional_segs.is_empty()) {
            continue;
        }
        let read = |name: &Symbol, ty: &Ty| with_ty(Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() }), ty.clone());
        let send = |recv: Expr, method: &str, args: Vec<Expr>, ty: Ty| {
            with_ty(
                Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true }),
                ty,
            )
        };
        let nil_lit = || with_ty(Expr::new(span, ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
        let mut stmts = Vec::new();
        if cruby && has_extra && !positional_segs.is_empty() {
            // On CRuby, Rails accepts route path segments by keyword as well as
            // positionally (e.g. `edit_item_path(id: 0)` or overriding a route
            // default `account_item_path(account_id: 1, id: 7)`). Default
            // positional segments to `nil` in the Ruby method body (leaving
            // `f.signature` unchanged so emitted `.rbs` keeps the route's
            // required/optional contract), extract matching keys from
            // `**__rh_extra`, and fall back to any original segment default
            // before coercion and the missing-segment guard.
            let mut orig_defaults: Vec<Option<Expr>> = Vec::with_capacity(positional_segs.len());
            for (idx, _, _, _) in &positional_segs {
                let prev = f.params[*idx].default.take();
                f.params[*idx].default = Some(nil_lit());
                orig_defaults.push(prev);
            }
            let extra_sym = Symbol::from("__rh_extra");
            let hash_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
            let hash_const = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] });
            if has_pos_extra {
                // When `__rh_extra = nil` is positional and preceding segments
                // default to `nil`, Ruby packs keyword-only or trailing-keyword
                // calls (e.g. `group_path(id: 42)` or `board_card_path("s", id: 42)`)
                // into the first omitted positional segment as a Hash. Lift that
                // Hash into `__rh_extra` (duping so caller Hashes stay unmutated)
                // and reset the segment to `nil` before keyword extraction below.
                for (_, name, pty, _) in &positional_segs {
                    let extra_is_nil = send(read(&extra_sym, &hash_ty), "nil?", vec![], Ty::Bool);
                    let seg_is_hash = send(read(name, pty), "is_a?", vec![hash_const.clone()], Ty::Bool);
                    let lift_cond = with_ty(
                        Expr::new(
                            span,
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::And,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: extra_is_nil,
                                right: seg_is_hash,
                            },
                        ),
                        Ty::Bool,
                    );
                    let dup_seg = send(read(name, pty), "dup", vec![], hash_ty.clone());
                    let assign_extra = Expr::new(
                        span,
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: VarId(0), name: extra_sym.clone() },
                            value: dup_seg,
                        },
                    );
                    let clear_seg = Expr::new(
                        span,
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                            value: nil_lit(),
                        },
                    );
                    stmts.push(with_ty(
                        Expr::new(
                            span,
                            ExprNode::If {
                                cond: lift_cond,
                                then_branch: Expr::new(span, ExprNode::Seq { exprs: vec![assign_extra, clear_seg] }),
                                else_branch: nil_lit(),
                            },
                        ),
                        Ty::Nil,
                    ));
                }
            }
            for ((_, name, pty, _), orig_default) in positional_segs.iter().zip(orig_defaults) {
                let sym_key = lit_sym(name.clone());
                let is_nil = send(read(name, pty), "nil?", vec![], Ty::Bool);
                let has_key = if has_pos_extra {
                    let extra_is_hash = send(read(&extra_sym, &hash_ty), "is_a?", vec![hash_const.clone()], Ty::Bool);
                    let raw_has_key = send(read(&extra_sym, &hash_ty), "key?", vec![sym_key.clone()], Ty::Bool);
                    with_ty(
                        Expr::new(
                            span,
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::And,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: extra_is_hash,
                                right: raw_has_key,
                            },
                        ),
                        Ty::Bool,
                    )
                } else {
                    send(read(&extra_sym, &hash_ty), "key?", vec![sym_key.clone()], Ty::Bool)
                };
                let extracted = if has_pos_extra {
                    // Dup before delete so a Hash passed directly as the last positional arg is never mutated.
                    let dup_extra = Expr::new(
                        span,
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: VarId(0), name: extra_sym.clone() },
                            value: send(read(&extra_sym, &hash_ty), "dup", vec![], hash_ty.clone()),
                        },
                    );
                    let del = send(read(&extra_sym, &hash_ty), "delete", vec![sym_key], Ty::Untyped);
                    Expr::new(span, ExprNode::Seq { exprs: vec![dup_extra, del] })
                } else {
                    send(read(&extra_sym, &hash_ty), "delete", vec![sym_key], Ty::Untyped)
                };
                let non_nil_default = orig_default
                    .filter(|d| !matches!(&*d.node, ExprNode::Lit { value: Literal::Nil }));
                let stmt = if let Some(default_expr) = non_nil_default {
                    let chosen = with_ty(
                        Expr::new(
                            span,
                            ExprNode::If {
                                cond: has_key,
                                then_branch: extracted,
                                else_branch: default_expr,
                            },
                        ),
                        pty.clone(),
                    );
                    let assign = Expr::new(
                        span,
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                            value: chosen,
                        },
                    );
                    with_ty(
                        Expr::new(
                            span,
                            ExprNode::If {
                                cond: is_nil,
                                then_branch: assign,
                                else_branch: nil_lit(),
                            },
                        ),
                        Ty::Nil,
                    )
                } else {
                    let cond = with_ty(
                        Expr::new(
                            span,
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::And,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: is_nil,
                                right: has_key,
                            },
                        ),
                        Ty::Bool,
                    );
                    let assign = Expr::new(
                        span,
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() },
                            value: extracted,
                        },
                    );
                    with_ty(
                        Expr::new(
                            span,
                            ExprNode::If {
                                cond,
                                then_branch: assign,
                                else_branch: nil_lit(),
                            },
                        ),
                        Ty::Nil,
                    )
                };
                stmts.push(stmt);
            }
        }
        if cruby {
            // On CRuby/JRuby, untyped values (such as a `Data.define` struct
            // member holding an ActiveRecord record, or a record passed by
            // keyword `id: record`) may reach a generated `RouteHelpers.*_path`
            // without call-site `.id`/`.to_param` projection. Coerce any
            // `ActiveRecord::Base` segment via `to_param` before the emptiness
            // guard and interpolation, matching Rails' `ActionDispatch::Routing::RouteSet`.
            let ar_base = Expr::new(
                span,
                ExprNode::Const {
                    path: vec![Symbol::from("ActiveRecord"), Symbol::from("Base")],
                },
            );
            for (_, name, pty, _) in &positional_segs {
                if name.as_str() == "format" {
                    continue;
                }
                let is_record = send(read(name, pty), "is_a?", vec![ar_base.clone()], Ty::Bool);
                let to_param = send(read(name, pty), "to_param", vec![], Ty::Untyped);
                let assign = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var {
                            id: VarId(0),
                            name: name.clone(),
                        },
                        value: to_param,
                    },
                );
                stmts.push(with_ty(
                    Expr::new(
                        span,
                        ExprNode::If {
                            cond: is_record,
                            then_branch: assign,
                            else_branch: nil_lit(),
                        },
                    ),
                    Ty::Nil,
                ));
            }
        }
        if !required.is_empty() {
            let blank = |name: &Symbol, ty: &Ty| {
                let text = send(read(name, ty), "to_s", vec![], Ty::Str);
                send(text, "empty?", vec![], Ty::Bool)
            };
            let cond = required
                .iter()
                .map(|(n, t)| blank(n, t))
                .reduce(|a, b| {
                    with_ty(
                        Expr::new(
                            span,
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::Or,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: a,
                                right: b,
                            },
                        ),
                        Ty::Bool,
                    )
                })
                .expect("a required segment");
            let array = |elements: Vec<Expr>| Expr::new(span, ExprNode::Array { elements, style: ArrayStyle::Brackets });
            let error_class = Expr::new(
                span,
                ExprNode::Const { path: vec![Symbol::from("ActionController"), Symbol::from("UrlGenerationError")] },
            );
            // Each value as a `String?` (`p.nil? ? nil : p.to_s`): Rails shows a
            // given value as its `to_param` and a nil as `nil`, and the runtime
            // takes them typed.
            let opt_str = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
            let shown = |name: &Symbol, ty: &Ty| {
                with_ty(
                    Expr::new(
                        span,
                        ExprNode::If {
                            cond: send(read(name, ty), "nil?", vec![], Ty::Bool),
                            then_branch: nil_lit(),
                            else_branch: send(read(name, ty), "to_s", vec![], Ty::Str),
                        },
                    ),
                    opt_str.clone(),
                )
            };
            let raise_of = |method: &str, args: Vec<Expr>| {
                let error = send(error_class.clone(), method, args, Ty::Untyped);
                with_ty(
                    Expr::new(span, ExprNode::Send { recv: None, method: Symbol::from("raise"), args: vec![error], block: None, parenthesized: false }),
                    Ty::Nil,
                )
            };
            let choose = |cond: Expr, then_branch: Expr, else_branch: Expr, ty: Ty| {
                with_ty(Expr::new(span, ExprNode::If { cond, then_branch, else_branch }), ty)
            };
            let either = |a: Expr, b: Expr| {
                with_ty(
                    Expr::new(span, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: crate::expr::BoolOpSurface::Symbol, left: a, right: b }),
                    Ty::Bool,
                )
            };
            let entry = |name: &str, shown: Expr| {
                with_ty(
                    Expr::new(
                        span,
                        ExprNode::StringInterp { parts: vec![InterpPart::Text { value: format!("{name}: ") }, InterpPart::Expr { expr: shown }] },
                    ),
                    Ty::Str,
                )
            };
            let missing = raise_of(
                "missing_segments",
                vec![
                    lit_str(controller.clone()),
                    lit_str(action.clone()),
                    array(required.iter().map(|(n, _)| lit_str(n.as_str().to_string())).collect()),
                    array(required.iter().map(|(n, t)| shown(n, t)).collect()),
                ],
            );
            let mut names = Vec::new();
            let mut entries = Vec::new();
            let mut unmatched = Vec::new();
            let mut fails: Option<Expr> = None;
            let mut given: Option<Expr> = None;
            for (_, name, ty, is_req) in &positional_segs {
                names.push(lit_str(name.as_str().to_string()));
                let text = entry(name.as_str(), send(read(name, ty), "inspect", vec![], Ty::Str));
                if *is_req {
                    entries.push(text);
                    let fail = if target.required_values.contains(name.as_str()) {
                        blank(name, ty)
                    } else {
                        send(read(name, ty), "nil?", vec![], Ty::Bool)
                    };
                    unmatched.push(choose(fail.clone(), lit_str(format!(":{}", name.as_str())), lit_str(String::new()), Ty::Str));
                    fails = Some(match fails.take() {
                        Some(f) => either(f, fail),
                        None => fail,
                    });
                } else {
                    let absent = send(read(name, ty), "nil?", vec![], Ty::Bool);
                    entries.push(choose(absent.clone(), lit_str(String::new()), text, Ty::Str));
                    let present = send(absent, "!", vec![], Ty::Bool);
                    given = Some(match given.take() {
                        Some(g) => either(g, present),
                        None => present,
                    });
                }
            }
            let mut omitted_flags: Vec<(usize, Symbol)> = Vec::new();
            for (i, p) in f.params.iter().enumerate().filter(|(_, p)| p.keyword && !p.rest) {
                let ty = param_tys.get(i).cloned().unwrap_or(Ty::Untyped);
                let name = p.name.as_str();
                if target.segments.contains(name) {
                    names.push(lit_str(name.to_string()));
                    entries.push(entry(name, send(read(&p.name, &ty), "inspect", vec![], Ty::Str)));
                    continue;
                }
                if !p.default.as_ref().is_some_and(|d| matches!(&*d.node, ExprNode::Lit { value: Literal::Nil })) {
                    continue;
                }
                let flag = Symbol::from(format!("__rh_no_{name}"));
                // Not the flag on Spinel, where an assignment in a default does not reach the body: `page: nil` reads as omitted there.
                let is_omitted = || {
                    if cruby {
                        with_ty(Expr::new(span, ExprNode::Var { id: VarId(0), name: flag.clone() }), Ty::Bool)
                    } else {
                        send(read(&p.name, &ty), "nil?", vec![], Ty::Bool)
                    }
                };
                let present = send(is_omitted(), "!", vec![], Ty::Bool);
                given = Some(match given.take() {
                    Some(g) => either(g, present),
                    None => present,
                });
                if name != "anchor" {
                    let as_given = send(read(&p.name, &ty), "inspect", vec![], Ty::Str);
                    // The call sites wrote the scalar's `to_s`, so `page: 2` would show as `page: "2"`.
                    let value = if bare_options.contains(&(f.name.clone(), p.name.clone())) {
                        choose(
                            send(read(&p.name, &ty), "nil?", vec![], Ty::Bool),
                            lit_str("nil".to_string()),
                            send(read(&p.name, &ty), "to_s", vec![], Ty::Str),
                            Ty::Str,
                        )
                    } else {
                        as_given
                    };
                    names.push(lit_str(name.to_string()));
                    entries.push(choose(is_omitted(), lit_str(String::new()), entry(name, value), Ty::Str));
                }
                if cruby {
                    omitted_flags.push((i, flag));
                }
            }
            if let Some(format) = &target.format {
                names.push(lit_str("format".to_string()));
                entries.push(lit_str(format!("format: :{format}")));
            }
            let extra = Expr::new(span, ExprNode::Var { id: VarId(0), name: Symbol::from("__rh_extra") });
            if has_extra {
                let hash_const = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] });
                let present = if has_pos_extra {
                    send(extra.clone(), "is_a?", vec![hash_const], Ty::Bool)
                } else {
                    send(send(extra.clone(), "empty?", vec![], Ty::Bool), "!", vec![], Ty::Bool)
                };
                given = Some(match given.take() {
                    Some(g) => either(g, present),
                    None => present,
                });
            }
            let mut unmatched_args =
                vec![lit_str(controller.clone()), lit_str(action.clone()), array(names), array(entries), array(unmatched)];
            let unmatched_error = if has_extra {
                unmatched_args.push(extra);
                "unmatched_constraints_with"
            } else {
                "unmatched_constraints"
            };
            // Not for an empty segment: beside an option Rails builds the path with it.
            let unmatched_raise =
                choose(fails.expect("a required segment"), raise_of(unmatched_error, unmatched_args), nil_lit(), Ty::Nil);
            let always_unmatched = target.format.is_some() || required.iter().any(|(n, _)| target.required_values.contains(n.as_str()));
            for (i, flag) in omitted_flags {
                let set = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: VarId(0), name: flag },
                        value: with_ty(Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }), Ty::Bool),
                    },
                );
                f.params[i].default = Some(with_ty(Expr::new(span, ExprNode::Seq { exprs: vec![set, nil_lit()] }), Ty::Nil));
            }
            let raise = if always_unmatched {
                unmatched_raise
            } else if let Some(given) = given {
                choose(given, unmatched_raise, missing, Ty::Nil)
            } else {
                missing
            };
            let guard = choose(cond, raise, nil_lit(), Ty::Nil);
            stmts.push(guard);
        }
        let ty = f.body.ty.clone();
        let body = std::mem::replace(&mut f.body, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
        stmts.push(body);
        f.body = Expr { ty, ..Expr::new(span, ExprNode::Seq { exprs: stmts }) };
    }
}

/// `a && b`, for the resolver's arm conditions.
fn and(a: Expr, b: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::And,
            surface: crate::expr::BoolOpSurface::Symbol,
            left: a,
            right: b,
        },
    )
}

/// The generated resolver for a hash-form `url_for`. `extras` are the
/// option keys beside `controller:`/`action:`, sorted — one function per
/// distinct set, so each keeps TYPED params instead of taking a
/// `Hash[Symbol, untyped]` bag. Shared with the view lowerer, which
/// emits the call.
pub fn url_options_helper_name(extras: &[String]) -> String {
    if extras.is_empty() {
        "path_for_controller_action".to_string()
    } else {
        format!("path_for_controller_action_{}", extras.join("_"))
    }
}

/// Resolvers for the hash-form `url_for` — `link_to text, {controller:
/// controller_name, action: action_name, page: @page + 1}`, which is how
/// every lobsters index paginates.
///
/// Rails resolves that against the route set at render time. A compile-
/// time resolution is impossible here for the reason the shape exists at
/// all: `controller_name`/`action_name` are runtime reads, and the view
/// holding them (`home/index`) is rendered by eight different actions.
/// So generate the LOOKUP instead — a function per extra-key set,
/// carrying the table of every route whose dynamic segments are exactly
/// those extras, keyed on `"controller#action"`.
///
/// Left unresolved, the options hash reached the tag renderer and each
/// key became an HTML attribute: `<a href-controller="home"
/// href-action="newest" href-page="2">`, i.e. no href at all — a dead
/// "Page 2 >>" link on /, /newest, /recent, /comments, /replies and
/// /moderations.
pub fn lower_url_option_helpers(app: &App) -> Vec<LibraryFunction> {
    let mut extra_sets: Vec<Vec<String>> = Vec::new();
    for view in &app.views {
        collect_url_option_key_sets(&view.body, &mut extra_sets);
    }
    extra_sets.sort();
    extra_sets.dedup();
    if extra_sets.is_empty() {
        return Vec::new();
    }
    let flat = flatten_routes_for_helpers(app);
    let module_path = vec![Symbol::from("RouteHelpers")];
    extra_sets
        .iter()
        .map(|extras| build_url_options_function(&module_path, extras, &flat))
        .collect()
}

/// `RouteHelpers.path_for_params(controller, action, params, recall)`: a
/// URL built from a Hash only known at run time (lobsters' moderation log
/// pages through `link_to "Page 2", @moderation_params.merge(page: 2)`),
/// as Rails' route generation answers it. The request's controller and
/// action stand for the ones the Hash leaves out, but a Hash that names a
/// controller, or a nil action, is the index (`action ||= "index"`).
///
/// Rails' Journey: a candidate is a GET route of that controller#action
/// whose every segment the Hash or the request's path parameters supply;
/// the one whose segments the Hash names most wins, the first written on
/// a tie; the rest of the Hash is the query string, less the parts of
/// the route as written (an optional segment it could not place is
/// dropped, not moved to the query). Generated only for an app whose
/// views build such a URL.
/// A path segment's dynamic part: the literal before it (`~` of `~:username`), its name, and the literal after it (`.png` of
/// `:short_id.png`), which Rails' `[^/.?]+` segment never holds.
fn dynamic_segment(seg: &str) -> Option<(&str, &str, &str)> {
    if let Some(glob) = seg.strip_prefix('*') {
        return Some(("", glob, ""));
    }
    let colon = seg.find(':')?;
    let (prefix, rest) = (&seg[..colon], &seg[colon + 1..]);
    let end = rest.find('.').unwrap_or(rest.len());
    Some((prefix, &rest[..end], &rest[end..]))
}

fn lower_dynamic_url_helper(app: &App, module_path: &[Symbol], flat: &[FlatRoute]) -> Option<LibraryFunction> {
    if !app.views.iter().any(|v| crate::lower::view_to_library::view_uses_dynamic_url_hash(&v.body)) {
        return None;
    }
    // Every controller's, not only the linking views' own: a shared partial renders under any controller, and the Hash can name one.
    let controllers: std::collections::BTreeSet<String> = flat
        .iter()
        .filter(|r| r.method == HttpMethod::Get)
        .map(|r| controller_symbol(r.controller.0.as_str()))
        .collect();
    let mut arms = String::new();
    for controller in &controllers {
        let mut actions: Vec<&Symbol> = Vec::new();
        for r in flat.iter().filter(|r| r.method == HttpMethod::Get && controller_symbol(r.controller.0.as_str()) == *controller) {
            if !actions.contains(&&r.action) {
                actions.push(&r.action);
            }
        }
        for action in actions {
            let _ = std::fmt::Write::write_fmt(&mut arms, format_args!("  if key == \"{controller}#{action}\"\n"));
            for r in flat.iter().filter(|r| r.method == HttpMethod::Get && controller_symbol(r.controller.0.as_str()) == *controller && &r.action == action) {
                // This variant's own segments (an expanded optional group carries its siblings' names too).
                let names: Vec<String> = r.path.split('/').filter_map(dynamic_segment).map(|(_, name, _)| name.to_string()).collect();
                let present: Vec<String> = names.iter().map(|p| format!("(given.key?(\"{p}\") || recall.key?(\"{p}\"))")).collect();
                let cond = if present.is_empty() { "true".to_string() } else { present.join(" && ") };
                let score: Vec<String> = names.iter().map(|p| format!("(given.key?(\"{p}\") ? 1 : 0)")).collect();
                let score = if score.is_empty() { "0".to_string() } else { score.join(" + ") };
                let path = r
                    .path
                    .split('/')
                    .map(|seg| match dynamic_segment(seg) {
                        Some((prefix, p, suffix)) => format!(
                            "{prefix}#{{given.key?(\"{p}\") ? given.fetch(\"{p}\", \"\").to_s : recall.fetch(\"{p}\", \"\")}}{suffix}"
                        ),
                        None => seg.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let written: Vec<String> = r
                    .source_path
                    .split(|c: char| c == '/' || c == '(' || c == ')')
                    .filter_map(dynamic_segment)
                    .map(|(_, p, _)| format!("\"{p}\""))
                    .collect();
                let _ = std::fmt::Write::write_fmt(
                    &mut arms,
                    format_args!(
                        "    if {cond}\n      score = {score}\n      if score > best\n        best = score\n        path = \"{path}\"\n        parts = [{}]\n      end\n    end\n",
                        written.join(", ")
                    ),
                );
            }
            arms.push_str("  end\n");
        }
    }
    let source = format!(
        "def self.path_for_params(controller, action, params, recall)\n\
         \x20 given = {{}}\n\
         \x20 params.each {{ |k, v| given[k.to_s] = v }}\n\
         \x20 c = given.key?(\"controller\") ? given.fetch(\"controller\", \"\").to_s : controller\n\
         \x20 named = given.fetch(\"action\", nil)\n\
         \x20 a = named.nil? ? (given.key?(\"controller\") || given.key?(\"action\") ? \"index\" : action) : named.to_s\n\
         \x20 key = c.gsub(\"::\", \"_\").gsub(\"/\", \"_\") + \"#\" + a\n\
         \x20 best = -1\n\
         \x20 path = \"\"\n\
         \x20 parts = []\n\
         {arms}\
         \x20 raise \"no route matches \" + key if best < 0\n\
         \x20 rest = {{}}\n\
         \x20 given.each {{ |k, v| rest[k] = v unless k == \"controller\" || k == \"action\" || parts.include?(k) }}\n\
         \x20 query = ActiveSupport.to_query(rest)\n\
         \x20 query.empty? ? path : path + \"?\" + query\n\
         end\n"
    );
    let method = crate::runtime_src::parse_methods(&source).ok()?.into_iter().next()?;
    let params_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) };
    let recall_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) };
    Some(LibraryFunction {
        module_path: module_path.to_vec(),
        name: Symbol::from("path_for_params"),
        unsupported_formals: None,
        has_anonymous_block: false,
        params: method.params.clone(),
        body: method.body,
        signature: Some(fn_sig(
            vec![
                (Symbol::from("controller"), Ty::Str),
                (Symbol::from("action"), Ty::Str),
                (Symbol::from("params"), params_ty),
                (Symbol::from("recall"), recall_ty),
            ],
            Ty::Str,
        )),
        effects: EffectSet::default(),
        is_async: false,
    })
}

/// Every url-options hash in a view: a Hash literal in the URL argument
/// of `link_to`, `link_to_if` or `button_to`, whose keys are all Symbols
/// and include `controller` (no `action` is the index). Yields the
/// keys other than those two, sorted.
///
/// The view lowerer resolves a url-options hash only in that URL
/// argument (`emit_url_options_hash`), so this looks only there. A Hash
/// in another place renders as it is: a Stimulus `data:` hash
/// (`data: { controller: "menu", action: "menu#open" }`) has the same
/// keys, and it is `data-*` attributes, not a URL.
pub(crate) fn collect_url_option_key_sets(e: &Expr, out: &mut Vec<Vec<String>>) {
    if let ExprNode::Send { recv: None, method, args, block, .. } = &*e.node {
        // The block form puts the URL first; the positional form puts
        // the label first, as `classify_view_helper` reads it.
        let url = if block.is_some() && matches!(method.as_str(), "link_to" | "button_to") {
            args.first()
        } else {
            match crate::lower::view::classify_view_helper(method.as_str(), args) {
                Some(crate::lower::view::ViewHelperKind::LinkTo { url, .. })
                | Some(crate::lower::view::ViewHelperKind::LinkToIf { url, .. })
                | Some(crate::lower::view::ViewHelperKind::ButtonTo { target: url, .. }) => {
                    Some(url)
                }
                _ => None,
            }
        };
        if let Some(url) = url {
            collect_url_options_in_url(url, out);
        }
    }
    e.node.for_each_child(&mut |c| collect_url_option_key_sets(c, out));
}

/// The URL shapes `emit_url_arg` resolves to a url-options hash: the
/// Hash itself, a `.merge` on it, and each branch of a conditional.
fn collect_url_options_in_url(url: &Expr, out: &mut Vec<Vec<String>>) {
    match &*url.node {
        ExprNode::If { then_branch, else_branch, .. } => {
            collect_url_options_in_url(then_branch, out);
            collect_url_options_in_url(else_branch, out);
        }
        ExprNode::Send { recv: Some(base), method, args, block: None, .. }
            if method.as_str() == "merge" && args.len() == 1 && url_hash_names_action(base) =>
        {
            collect_url_options_in_url(base, out);
        }
        ExprNode::Hash { entries, .. } => {
            let keys: Option<Vec<String>> = entries
                .iter()
                .map(|(k, _)| match &*k.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        Some(value.as_str().to_string())
                    }
                    _ => None,
                })
                .collect();
            if let Some(keys) = keys {
                // No action is the controller's index (`emit_url_options_hash`).
                if keys.iter().any(|k| k == "controller") {
                    let mut extras: Vec<String> = keys
                        .into_iter()
                        .filter(|k| k != "controller" && k != "action")
                        .collect();
                    extras.sort();
                    out.push(extras);
                }
            }
        }
        _ => {}
    }
}

/// A url-options Hash literal with an `action:` key that is not a literal
/// `nil`. Under a `.merge` the merged keys could name the action, so only
/// such a base resolves there (`emit_url_options_hash`); any other is
/// left to `path_for_params`.
pub(crate) fn url_hash_names_action(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "action")
                && !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil })
        }),
        ExprNode::Send { recv: Some(base), method, args, block: None, .. }
            if method.as_str() == "merge" && args.len() == 1 =>
        {
            url_hash_names_action(base)
        }
        _ => false,
    }
}

/// One resolver: `path_for_controller_action_page(controller, action,
/// page)`. Body is an if-chain over `"#{controller}##{action}"` — an
/// if-chain rather than a `case` so every target's expression emitter
/// renders it without pattern-match support. The fall-through raises,
/// which is what Rails does for an unroutable `url_for`
/// (`ActionController::UrlGenerationError`); returning some invented
/// path would ship a wrong link instead of reporting the gap.
fn build_url_options_function(
    module_path: &[Symbol],
    extras: &[String],
    flat: &[FlatRoute],
) -> LibraryFunction {
    let no_slugs = crate::det::HashSet::default();
    let key_expr = Expr::new(
        Span::synthetic(),
        ExprNode::StringInterp {
            parts: vec![
                InterpPart::Expr { expr: var_ref("controller") },
                InterpPart::Text { value: "#".to_string() },
                InterpPart::Expr { expr: var_ref("action") },
            ],
        },
    );
    // Candidates, per `"controller#action"`, in the order Rails' own
    // generation answers them (checked against actionpack 8.1 for
    // lobsters' `get "/top(/:length(/page/:page))"`):
    //
    //   1. EXACT — a GET whose dynamic segments are exactly the extras.
    //      `/newest/page/:page` for `{…, page:}`.
    //   2. RECALL — one with more segments, when the request's own path
    //      parameters supply each one the hash leaves out, most segments
    //      first. Rails fills them from the current request: on
    //      `/top/1y`, `{controller:, action:, page: 2}` is
    //      `/top/1y/page/2`.
    //   3. DROP — the most specific one whose segments are a subset of
    //      the extras, when every extra it leaves out is a segment of
    //      that action's routes: an optional segment Rails cannot place
    //      is dropped, not moved to the query. On `/top?length=1y` there
    //      is no `:length` to recall and Rails answers `/top`.
    //
    // `/newest/:user/page/:page` is never a candidate for another
    // action's link: every arm is keyed on the controller#action.
    let mut groups: Vec<(String, Vec<&FlatRoute>)> = Vec::new();
    for route in flat {
        if route.method != HttpMethod::Get {
            continue;
        }
        let key = format!(
            "{}#{}",
            controller_symbol(route.controller.0.as_str()),
            route.action.as_str()
        );
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, rs)) => rs.push(route),
            None => groups.push((key, vec![route])),
        }
    }
    let sorted = |r: &FlatRoute| {
        let mut p = r.path_params.clone();
        p.sort();
        p
    };
    let recall_ref = || var_ref("recall");
    let mut arms: Vec<(String, Option<Expr>, Expr)> = Vec::new();
    for (key, routes) in &groups {
        if let Some(r) = routes.iter().find(|r| sorted(r) == extras) {
            arms.push((key.clone(), None, build_path_expr(&r.path, &r.path_params, &no_slugs)));
            continue;
        }
        let mut supers: Vec<&&FlatRoute> = routes
            .iter()
            .filter(|r| {
                let p = sorted(r);
                p.len() > extras.len() && extras.iter().all(|x| p.contains(x))
            })
            .collect();
        supers.sort_by_key(|r| std::cmp::Reverse(r.path_params.len()));
        let mut seen_paths: crate::det::HashSet<&str> = crate::det::HashSet::default();
        for r in supers {
            if !seen_paths.insert(r.path.as_str()) {
                continue;
            }
            let missing: Vec<&String> =
                r.path_params.iter().filter(|p| !extras.contains(p)).collect();
            let mut cond: Option<Expr> = None;
            let mut binds: Vec<Expr> = Vec::new();
            for m in &missing {
                let has = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(recall_ref()),
                        method: Symbol::from("key?"),
                        args: vec![lit_str(m.to_string())],
                        block: None,
                        parenthesized: true,
                    },
                );
                cond = Some(match cond {
                    None => has,
                    Some(c) => and(c, has),
                });
                binds.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var {
                            id: VarId(0),
                            name: Symbol::from(m.as_str()),
                        },
                        value: Expr::new(
                            Span::synthetic(),
                            ExprNode::Send {
                                recv: Some(recall_ref()),
                                method: Symbol::from("fetch"),
                                args: vec![lit_str(m.to_string()), lit_str(String::new())],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                ));
            }
            binds.push(build_path_expr(&r.path, &r.path_params, &no_slugs));
            arms.push((
                key.clone(),
                cond,
                Expr::new(Span::synthetic(), ExprNode::Seq { exprs: binds }),
            ));
        }
        let family: crate::det::HashSet<&String> =
            routes.iter().flat_map(|r| r.path_params.iter()).collect();
        let drop = routes
            .iter()
            .filter(|r| {
                let p = sorted(r);
                p.len() < extras.len()
                    && p.iter().all(|x| extras.contains(x))
                    && extras.iter().all(|x| p.contains(x) || family.contains(x))
            })
            .max_by_key(|r| r.path_params.len());
        if let Some(r) = drop {
            arms.push((key.clone(), None, build_path_expr(&r.path, &r.path_params, &no_slugs)));
        }
    }
    // Innermost else. `raise` reads as a Send on every target that
    // emits this module.
    let unroutable = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: Symbol::from("raise"),
            args: vec![Expr::new(
                Span::synthetic(),
                ExprNode::StringInterp {
                    parts: vec![
                        InterpPart::Text { value: "no route matches ".to_string() },
                        InterpPart::Expr { expr: key_expr.clone() },
                    ],
                },
            )],
            block: None,
            parenthesized: false,
        },
    );
    // Fold the arms into a nested if/else, last arm outermost-last.
    let mut body = unroutable;
    for (key, extra_cond, path) in arms.into_iter().rev() {
        let is_key = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(key_expr.clone()),
                method: Symbol::from("=="),
                args: vec![lit_str(key)],
                block: None,
                parenthesized: false,
            },
        );
        body = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: match extra_cond {
                    None => is_key,
                    Some(c) => and(is_key, c),
                },
                then_branch: path,
                else_branch: body,
            },
        );
    }
    let names: Vec<String> = std::iter::once("controller".to_string())
        .chain(std::iter::once("action".to_string()))
        .chain(extras.iter().cloned())
        .collect();
    // The request's path parameters, last: what the RECALL arms read.
    let recall_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) };
    LibraryFunction {
        module_path: module_path.to_vec(),
        name: Symbol::from(url_options_helper_name(extras)),
        unsupported_formals: None,
        has_anonymous_block: false,
        params: names
            .iter()
            .map(|n| Param::positional(Symbol::from(n.clone())))
            .chain(std::iter::once(Param::positional(Symbol::from("recall"))))
            .collect(),
        body,
        signature: Some(fn_sig(
            names
                .iter()
                .map(|n| (Symbol::from(n.clone()), Ty::Str))
                .chain(std::iter::once((Symbol::from("recall"), recall_ty)))
                .collect(),
            Ty::Str,
        )),
        effects: EffectSet::default(),
        is_async: false,
    }
}

/// Does the route's resource model override `to_param`? Rails feeds a
/// path helper's `:id` segment from `record.to_param`, so an override
/// (lobsters' Story#to_param → short_id) makes the helper's id param
/// String-shaped, not Integer. The model is any `id_models` names.
fn model_overrides_to_param(controller: &str, helper_name: &str, app: &App) -> bool {
    let as_name = helper_name.strip_suffix("_path").unwrap_or(helper_name);
    crate::lower::routes::id_models(controller, as_name).iter().any(|model| named_model_overrides_to_param(model, app))
}

/// Whether the model named `model` fills its `:id` segment with a
/// String: it overrides `to_param`, or its primary key is not an
/// integer (`create_table id: :uuid`), where Rails' default
/// `to_param` — `id.to_s` — is a uuid the helper must take as a
/// String (roundhouse#90).
fn named_model_overrides_to_param(model: &str, app: &App) -> bool {
    app.models.iter().any(|m| m.name.0.as_str() == model && model_renders_own_param(m, app))
}

/// [`named_model_overrides_to_param`] for a model in hand, so a
/// namespaced one (`Admin::Topic`) is not lost to the name's round trip.
fn model_renders_own_param(m: &crate::dialect::Model, app: &App) -> bool {
    m.body.iter().any(|item| matches!(
        item,
        crate::dialect::ModelBodyItem::Method { method, .. }
            if method.name.as_str() == "to_param"
    )) || model_key_is_string(m, app)
}

fn model_key_is_string(model: &crate::dialect::Model, app: &App) -> bool {
    use crate::schema::ColumnType;
    app.schema
        .tables
        .get(&model.table.0)
        .and_then(|t| t.columns.iter().find(|c| c.primary_key))
        .is_some_and(|c| !matches!(c.col_type, ColumnType::Integer | ColumnType::BigInt))
}

fn build_helper_function(
    module_path: &[Symbol],
    helper_name: &str,
    route: &FlatRoute,
    app: &App,
    query_keys: &[QueryKey],
    // Segments a call site fills with a String — see
    // `string_segment_demand`. Overrides the name-based `id`-is-Integer
    // default for exactly those.
    string_segments: Option<&crate::det::HashSet<String>>,
    // `Some("json")` builds the MONOMORPHIZED variant a call site's
    // `format: :json` asks for — see `format_variant_demand`. The
    // extension is a literal here, so it costs the base helper nothing.
    ext: Option<&str>,
    form: HelperForm,
) -> LibraryFunction {
    let cruby = form.cruby;
    // `scope format: true`: the helper takes the format as one more
    // required, last segment param (`count.:format`).
    let format_required;
    let route = if route.format_required && route.required_path.is_none() {
        let mut r = route.clone();
        r.path.push_str(".:format");
        r.path_params.push("format".to_string());
        r.required_params = r.path_params.len();
        format_required = r;
        &format_required
    } else {
        route
    };
    let slug_id = model_overrides_to_param(route.controller.0.as_str(), helper_name, app);
    // Slugness is PER PARAM: a nested parent's segment names its model
    // directly (`story_id` in `/stories/:story_id/suggestions` → Story,
    // whose to_param is a short_id slug) — the owning route's
    // controller/helper say nothing about the parent. `<x>_id` params
    // consult model `<x>`; bare `id` (and unmatched stems) keep the
    // route-level heuristic. Typing a slug segment Int made every
    // strict-target call site passing `story.short_id` a C type error.
    let param_is_slug = |p: &str| -> bool {
        // A call site that fills the segment with a String settles it,
        // ahead of every name-based rule below.
        if string_segments.map(|s| s.contains(p)).unwrap_or(false) {
            return true;
        }
        if let Some(stem) = p.strip_suffix("_id") {
            if !stem.is_empty() && named_model_overrides_to_param(&crate::naming::camelize(stem), app) {
                return true;
            }
        }
        slug_id
    };
    let slug_params: crate::det::HashSet<String> = route
        .path_params
        .iter()
        .filter(|p| param_is_slug(p.as_str()))
        .cloned()
        .collect();
    // A trailing `(.:format)` is Rails' OPTIONAL format suffix, not a
    // path segment: the helper takes `format = nil` last and appends
    // `.<format>` only when given (`domain_path(d)` → "/domains/d",
    // `comments_path(:rss)` → "/comments.rss"). Without this the
    // literal parens land in the URL and `format` is demanded of every
    // caller.
    let has_format = route.path.ends_with("(.:format)");
    let path = route.path.strip_suffix("(.:format)").unwrap_or(&route.path);
    let mount_root = format!("{path}/");
    let path = if route.mount_root { mount_root.as_str() } else { path };
    let seg_params: Vec<String> = route
        .path_params
        .iter()
        .filter(|p| !(has_format && p.as_str() == "format"))
        .cloned()
        .collect();

    // Leading required-param count (clamped: a dropped `format` seg may
    // have been counted required upstream). Params beyond it come from
    // trailing Rails optional groups and take `nil` defaults.
    let required = route.required_params.min(seg_params.len());
    let nil_default = || {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil })
    };
    // `scope defaults: { user_id: "me" }` — the segment has a value
    // Rails supplies, so the helper takes it OPTIONALLY. campfire's
    // `resource :profile` lives under exactly that scope and every call
    // site writes a bare `user_profile_url`.
    //
    // Only honored when the defaulted params form a SUFFIX of the
    // signature. NOT because Ruby forbids the other shape — it does
    // not, `def f(a = "me", b)` is legal and binds `f(x)` to
    // `a="me", b=x`, which is exactly Rails' rule. The restriction is
    // for the STRICT targets: Rust has no default arguments, so the
    // emitter fills them at the CALL SITE by padding MISSING TRAILING
    // args (`expr::mod::current_class_method_param_tys`). A leading
    // default would be appended at the end instead of filled in place,
    // silently swapping the segments in the URL.
    //
    // What it costs, in campfire: push_subscriptions is routed under
    // `scope defaults: { user_id: "me" }`, so Rails accepts
    // `user_push_subscription_path(record)` — one arg for a two-segment
    // member route. Here that param stays required and the call raises
    // `wrong number of arguments (given 1, expected 2)`. The collection
    // helper is fine (its only defaulted param IS the suffix). Lifting
    // this means teaching the call-site padders to fill by position
    // from the left, not appending.
    let default_for = |p: &String| -> Option<&String> {
        route.param_defaults.iter().find(|(n, _)| n == p).map(|(_, (v, _))| v)
    };
    let defaults_are_a_suffix = seg_params
        .iter()
        .position(|p| default_for(p).is_some())
        .is_none_or(|first| seg_params[first..].iter().all(|p| default_for(p).is_some()));
    let seg_default = |p: &String| -> Option<Expr> {
        if !defaults_are_a_suffix {
            return None;
        }
        default_for(p).map(|v| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: crate::expr::Literal::Str { value: v.clone() } },
            )
        })
    };
    // A defaulted segment that is NOT part of the suffix becomes a
    // KEYWORD, and leaves the positional list entirely.
    //
    // campfire routes push_subscriptions under `scope defaults: {
    // user_id: "me" }`, so Rails accepts
    // `user_push_subscription_path(record)` — one argument for a
    // two-segment member route. Keeping `user_id` positional-with-a-
    // default is what Ruby would do and what the strict targets cannot:
    // Rust has no default arguments, so the emitter fills them at the
    // CALL SITE by padding MISSING TRAILING args, and a LEADING default
    // would be appended at the end instead of filled in place, silently
    // swapping the segments in the URL. Every call site in the corpus
    // passes only the non-defaulted segments, so the keyword form binds
    // all of them and the padder never sees the ambiguity.
    //
    // WHAT IT COSTS, and the direction is the point: Rails also accepts
    // `user_push_subscription_path(user, record)`, filling the segments
    // left to right. Against a keyword that is an ARITY ERROR — loud,
    // at the call site, naming the helper — rather than a URL with its
    // segments swapped. A wrong URL that returns 200 for the wrong
    // record is the failure this shape must not have.
    let keyworded_set = crate::lower::routes::keyworded_segments(route);
    let keyworded = |p: &String| -> bool { keyworded_set.contains(p) };
    let keyword_default = |p: &String| -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: crate::expr::Literal::Str {
                    value: default_for(p).cloned().unwrap_or_default(),
                },
            },
        )
    };
    let mut params: Vec<Param> = seg_params
        .iter()
        .enumerate()
        .filter(|(_, p)| !keyworded(p))
        .map(|(i, p)| {
            let sym = Symbol::from(p.clone());
            if let Some(d) = seg_default(p) {
                Param::with_default(sym, d)
            } else if i < required {
                Param::positional(sym)
            } else {
                Param::with_default(sym, nil_default())
            }
        })
        .collect();
    let mut sig_params: Vec<(Symbol, Ty)> = seg_params
        .iter()
        .enumerate()
        .filter(|(_, p)| !keyworded(p))
        .map(|(i, p)| {
            // Not `param_ty` for a defaulted segment: its default is the route table's text, so the type follows that `Str`, as the keyword half below does.
            if seg_default(p).is_some() {
                return (Symbol::from(p.clone()), Ty::Str);
            }
            let base = param_ty(p, slug_params.contains(p.as_str()));
            let ty = if i < required {
                base
            } else {
                Ty::Union { variants: vec![base, Ty::Nil].into() }
            };
            (Symbol::from(p.clone()), ty)
        })
        .collect();
    // The keyword half, in segment order, appended after the
    // positionals — `def f(id, user_id: "me")`.
    let mut segment_keyword_sig: Vec<crate::ty::Param> = Vec::new();
    for p in seg_params.iter().filter(|p| keyworded(p)) {
        let sym = Symbol::from(p.clone());
        params.push(Param::keyword(sym.clone(), Some(keyword_default(p))));
        segment_keyword_sig.push(crate::ty::Param {
            name: sym,
            // `Str`, NOT `param_ty` — the type has to follow the DEFAULT
            // this same loop just emitted, and `keyword_default` always
            // builds a `Literal::Str` because a route table stores its
            // defaults as text (`defaults: { user_id: "me" }`).
            //
            // `param_ty` answers a different question — it types a
            // SEGMENT, and anything ending `_id` is an Int unless a
            // call site proved otherwise. For a keyworded segment those
            // two answers were computed independently and disagreed:
            // `user_push_subscription_test_notifications_path(id,
            // user_id: "me")` declared `user_id` an `sp_int` and
            // defaulted it to a `char *`, so every call that let the
            // default apply failed the C build with an int-conversion.
            // One description, and the default is the one that is
            // always present.
            ty: crate::ty::Ty::Str.into(),
            kind: crate::ty::ParamKind::Keyword { required: false },
        });
    }
    let mut body = if route.required_path.is_some() || required < seg_params.len() {
        build_optional_path_expr(
            path,
            route.required_path.as_deref(),
            &seg_params,
            required,
            &slug_params,
        )
    } else {
        build_path_expr(path, &seg_params, &slug_params)
    };
    // A single optional default is omitted only when no format follows it.
    if let Some(p) = seg_params.get(required).filter(|_| seg_params.len() == required + 1 && ext.is_none_or(|ext| route.format.as_ref().is_some_and(|default| default.as_str() == ext)))
        && let Some((_, value, _)) = route.request_defaults.iter().find(|(name, _, _)| name == p) {
        let default = Expr::new(Span::synthetic(), ExprNode::Lit { value: value.clone() });
        let cond = with_ty(send_method(send_method(var_ref(p), "to_s", vec![]), "==", vec![send_method(default, "to_s", vec![])]), Ty::Bool);
        let omitted = build_path_expr(route.required_path.as_deref().unwrap_or("/"), &seg_params[..required], &slug_params);
        let omitted = if has_format {
            with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: with_ty(send_method(send_method(var_ref("format"), "to_s", vec![]), "==", vec![lit_str(String::new())]), Ty::Bool), then_branch: omitted, else_branch: body.clone() }), Ty::Str)
        } else { omitted };
        body = with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: omitted, else_branch: body }), Ty::Str);
    }
    // Rails' `(.:format)`: a route path spelled the `rails routes` way
    // ends in `(.:format)`, which gives the helper a trailing optional
    // positional — `comments_path(:rss)` → "/comments.rss".
    //
    // The KEYWORD spelling (`x_path(format: :json)`) is NOT a parameter:
    // `lower::route_format_suffix` turns it into a string concatenation
    // at the CALL SITE before this pass runs. Growing a parameter for it
    // was the obvious move and the wrong one — Rust and Go have no
    // default arguments, so widening a helper's signature broke every
    // call site that omitted the format, in every app, to serve the few
    // that pass one.
    if has_format {
        let format_sym = Symbol::from("format");
        params.push(Param::with_default(
            format_sym.clone(),
            Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil }),
        ));
        sig_params.push((
            format_sym.clone(),
            Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        ));
        // <path> + (format.to_s == "" ? "" : ".#{format}")
        //
        // Not bare `format`: the param is `String | Nil`, and a target
        // whose `if` wants a real Bool rejects Ruby truthiness on it.
        // Not `format.nil?` either — Go renders an omitted optional as
        // the zero value, so `nil?` folds to `false` there and every
        // caller who omitted the format gets a trailing dot in the URL.
        // `to_s == ""` reads "absent" correctly whether the target
        // spells absence as nil, None, or "".
        //
        // Every node carries `Ty::Str`: a conditional whose type is left
        // for the emitter to infer renders as the target's top type (Go
        // answered `interface{}` and then refused to `+` it onto a
        // string), and the IR knows the answer perfectly well.
        let dot_format = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::StringInterp {
                    parts: vec![
                        InterpPart::Text { value: ".".to_string() },
                        InterpPart::Expr { expr: var_ref("format") },
                    ],
                },
            ),
            Ty::Str,
        );
        let format_to_s = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref("format")),
                    method: Symbol::from("to_s"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Str,
        );
        let is_absent = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(format_to_s),
                    method: Symbol::from("=="),
                    args: vec![lit_str(String::new())],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        let suffix = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: is_absent,
                    then_branch: lit_str(String::new()),
                    else_branch: dot_format,
                },
            ),
            Ty::Str,
        );
        body = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(body),
                    method: Symbol::from("+"),
                    args: vec![suffix],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Str,
        );
    }
    // The monomorphized extension goes exactly where the dynamic one
    // above would: after the PATH and before the query string. That
    // placement is the whole point of this variant — `x_path(room_id: 2)
    // + ".json"` at the call site put it after `?room_id=2`, so the
    // parameter VALUE became "2.json" and the lookup missed.
    if let Some(ext) = ext
        && route.format.as_ref().is_none_or(|default| default.as_str() != ext)
    {
        body = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(body),
                    method: Symbol::from("+"),
                    args: vec![lit_str(format!(".{ext}"))],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Str,
        );
    }
    // Options a call site passes that name no segment become the query
    // string. KEYWORD params with `nil` defaults, so the call sites
    // already written (`autocompletable_users_path(room_id: room.id)`)
    // bind unchanged and every other caller is unaffected.
    //
    // `anchor:` is the one key that is not a query key: `path_for`
    // applies `add_params` and THEN `add_anchor`, so the fragment
    // trails the whole query string. Ordering it last in the `def` and
    // in the signature keeps the two readings of the helper agreeing.
    let (anchor_keys, plain_keys): (Vec<QueryKey>, Vec<QueryKey>) =
        query_keys.iter().cloned().partition(|k| k.anchor);
    let ordered_keys: Vec<QueryKey> =
        plain_keys.iter().chain(anchor_keys.iter()).cloned().collect();
    let query_keys: &[QueryKey] = &ordered_keys;
    let mut query_sig: Vec<crate::ty::Param> = Vec::new();
    if !query_keys.is_empty() {
        for key in query_keys {
            let sym = Symbol::from(key.name.clone());
            params.push(Param::keyword(sym.clone(), Some(nil_default())));
            // KEYWORD in the signature too, not just in the `def`.
            // `fn_sig` types every param `Required`, which renders the
            // `.rbs` as a positional — spinel binds from the signature,
            // so a keyword declared positionally is a call it cannot
            // make.
            // An array key takes `Array[T]`, where T is what the
            // SINGULAR key would have been: `user_ids: [ user.id ]`
            // carries ids, and `param_ty` is name-based, so the
            // singular is what it must be asked about.
            // A query value is a String on the wire. `id` / `*_id` stay
            // Integer because call sites pass `record.id` and the helper
            // calls `to_s` itself. Every other key — including a RECORD
            // standing in for `before:` / `after:` — is projected to
            // `.id.to_s` at the call site (`project_route_helper_ids`),
            // so typing it Integer is a seed that contradicts the emit:
            // spinel refuses `before: message.id.to_s` against `Integer?`.
            // A slug `to_param` is already a String. `record_slug:
            // Some(false)` used to override to Integer and is what made
            // campfire's messages_controller_test never link.
            let value_ty = if key.array {
                let elem = if form.boxed_for.is_some() { Ty::Untyped } else { param_ty(singular_key(&key.name), false) };
                Ty::Array { elem: std::sync::Arc::new(elem) }
            } else if key.hash {
                // Each value goes through `to_s`, whatever its type.
                Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) }
            } else if key.record_slug == Some(true) {
                Ty::Str
            } else {
                param_ty(&key.name, false)
            };
            query_sig.push(crate::ty::Param {
                name: sym,
                ty: Ty::Union { variants: vec![value_ty, Ty::Nil].into() }.into(),
                kind: crate::ty::ParamKind::Keyword { required: false },
            });
        }
        let plain_keys: Vec<_> = plain_keys.into_iter().filter(|key| !route.request_defaults.iter().any(|(name, _, _)| name == &key.name)).collect();
        body = append_query_string(body, &plain_keys, form);
        if cruby {
            body = append_cruby_extra_query(body, &mut params, &mut query_sig, anchor_keys.is_empty());
        }
        if let Some(anchor) = anchor_keys.first() {
            body = append_anchor(body, &anchor.name);
        }
    } else if cruby {
        body = append_cruby_extra_query(body, &mut params, &mut query_sig, true);
    }
    // The signature must agree with the `def` above about which params
    // are optional: `fn_sig` marks every param Required, so a helper
    // whose Ruby reads `def f(x = nil)` was declaring `(T x)` in its
    // `.rbs`. Harmless while nothing checked, and not harmless on a
    // strict target reading the sidecar as a seed — a 0-arg call site
    // against a Required declaration is the exact contradiction
    // spinel#3977 was about. `optional_names` is the set the `def`
    // actually defaulted, defaults-from-`scope` and trailing
    // nil-optionals alike.
    let optional_names: crate::det::HashSet<Symbol> = params
        .iter()
        .filter(|p| p.default.is_some())
        .map(|p| p.name.clone())
        .collect();
    let mark_optional = |t: Ty| -> Ty {
        let Ty::Fn(fn_ty) = t else { return t };
        let FnTy { params, block, ret, effects } = *fn_ty;
        Ty::Fn(Box::new(FnTy {
            params: params
                .into_iter()
                .map(|mut tp| {
                    if optional_names.contains(&tp.name) {
                        tp.kind = crate::ty::ParamKind::Optional;
                    }
                    tp
                })
                .collect(),
            block,
            ret,
            effects,
        }))
    };
    // Segment keywords ride with the query keywords: both are keyword
    // params in the `def`, and `fn_sig` types every param Required, so
    // declaring one positionally is a call spinel cannot make.
    query_sig.splice(0..0, segment_keyword_sig);
    let signature = match mark_optional(fn_sig(sig_params, Ty::Str)) {
        Ty::Fn(mut fn_ty) if !query_sig.is_empty() => {
            fn_ty.params.extend(query_sig);
            Ty::Fn(fn_ty)
        }
        other => other,
    };
    LibraryFunction {
        module_path: module_path.to_vec(),
        name: Symbol::from(helper_name),
        params,
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: Some(signature),
        effects: EffectSet::default(),
        is_async: false,
    }
}

/// Keyword names a call site may pass that are NOT query params, so
/// the demand survey must not turn them into one.
///
///   * `format:` is already handled — `lower::route_format_suffix`
///     monomorphizes the helper and removes the key ahead of this
///     survey, so a `format` reaching here is one that pass declined;
///   * the HOST-ONLY half of Rails' `RESERVED_OPTIONS` — `host:`,
///     `protocol:`, `port:`, and friends. `url_for` deletes all twelve
///     reserved keys before generating a path, and these seven describe
///     the host, which a `_path` renders not at all.
///     `lower::route_url_options` strips them at the call site; this
///     list is what stops the survey growing a parameter for one that
///     reaches it by another route (a `_url` spelling folded onto its
///     `_path` twin, say).
///
/// `anchor:` is deliberately NOT here. It is Rails' FRAGMENT, it does
/// belong on a path, and it IS harvested — as a [`QueryKey`] flagged
/// `anchor`, rendered `#tag` after the query string. Excluding it grew
/// no parameter while the call sites kept passing one, which is an
/// arity error on every lobsters page that links to `settings#external`.
///
/// A key naming one of the route's own path segments is excluded at the
/// call-site survey instead (it varies per route).
fn is_non_query_option(key: &str) -> bool {
    // `params:` is the query itself, rendered at run time through
    // `query_suffix` (`rewrites::route_helper_query_splat_index`), not
    // a key named "params".
    key == "format"
        || key == "params"
        || key == "script_name"
        || key == "original_script_name"
        || crate::lower::route_url_options::HOST_ONLY_OPTIONS.contains(&key)
}

/// One query key a helper must accept, and whether every call site
/// passes it an ARRAY (`user_ids: [ user.id ]`), which Rails renders as
/// repeated `k[]=v` pairs rather than one `k=v`.
///
/// Mixed usage across call sites resolves to SCALAR: one helper, one
/// signature, and the scalar rendering is the one that was already
/// shipping. A wrong URL is worse than a missing helper — the same
/// reasoning that kept arrays out entirely until now.
#[derive(Clone, Debug)]
pub(crate) struct QueryKey {
    pub(crate) name: String,
    pub(crate) array: bool,
    /// Every site passes a Hash literal of scalars (`domain_allow:
    /// { domain: d }`), which Rails renders as one `k[sub]=v` pair per
    /// entry, as `Hash#to_query` does.
    pub(crate) hash: bool,
    /// Rails' `anchor:` — rendered `#tag` AFTER every query key, which
    /// is the order `path_for` applies them in (`add_params` then
    /// `add_anchor`). Derived from the name, not surveyed: `anchor` is
    /// reserved, so a helper option spelled that way is the fragment
    /// whatever the caller meant by it.
    pub(crate) anchor: bool,
    /// Some site passes a model RECORD for this key; Rails renders it
    /// with `to_param`, and the call-site pass projects it the same way
    /// (`emit::ruby::library::project_record_arg`). `Some(true)` when
    /// that model overrides `to_param` (a slug: the key is a String),
    /// `Some(false)` when it does not (the id: an Integer).
    pub(crate) record_slug: Option<bool>,
}

/// Query-string keys each route helper is actually called with —
/// `autocompletable_users_path(room_id: room.id)` demands `room_id`.
///
/// Rails turns every option that is not a path segment into a query
/// param at call time; a generated helper has a fixed signature, so the
/// keys have to be known to appear in it. DEMAND-GATED for the same
/// reason the association-scope pass is: a helper nobody passes options
/// to keeps exactly the signature it had, so no corpus call site moves.
///
/// Surveyed over every body INCLUDING views, which is where most URL
/// helpers are called from and which the hook-body walk does not cover.
/// Segments a CALL SITE demonstrably fills with a String.
///
/// `param_ty` types an `id`-shaped segment Integer from its NAME. That
/// is a claim about the value, and a name cannot support it: campfire
/// writes `resources :qr_code` with no `QrCode` model behind it and
/// calls `qr_code_path(Base64.urlsafe_encode64(url))`. The generated
/// signature said `(Integer id)`, and on a strict target that is not a
/// warning — "a seed is trusted, so the emitted code would reinterpret
/// the value rather than convert it."
///
/// Answering it by NAME the other way (no model behind the route ⇒
/// String) was tried and is wrong: a route's name flattens what a
/// model's name nests (`Rooms::OpensController` ⇒ `rooms_open`), and an
/// `id` routinely belongs to a model the route never names —
/// campfire's `account_bot_path` carries a User id. Both misses retype
/// a segment whose call sites pass `record.id`, which breaks the emit
/// in the same direction it was meant to fix.
///
/// So the evidence is the call site itself, read off the analyzer's
/// type: only a segment somebody actually fills with a String is
/// demoted, and a helper nobody calls keeps the name-based default.
fn string_segment_demand(
    app: &App,
    helpers: &crate::det::HashMap<String, (Vec<String>, usize)>,
) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    type Demand = crate::det::HashMap<String, crate::det::HashSet<String>>;
    let mut out: Demand = Default::default();
    // A record whose model fills a segment with a String (its own `to_param`, a uuid key) is a String at that position too
    let string_keyed: crate::det::HashSet<String> = app
        .models
        .iter()
        .filter(|m| model_renders_own_param(m, app))
        .map(|m| m.name.0.as_str().to_string())
        .collect();
    let mut collect = |e: &Expr| {
        fn walk(
            e: &Expr,
            helpers: &crate::det::HashMap<String, (Vec<String>, usize)>,
            string_keyed: &crate::det::HashSet<String>,
            out: &mut Demand,
        ) {
            if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
                if let Some((segments, _)) = helpers.get(method.as_str()) {
                    // Positionals only — a trailing kwargs hash is the
                    // query/keyword half and names its own keys.
                    let positional = args
                        .iter()
                        .filter(|a| !matches!(&*a.node, ExprNode::Hash { kwargs: true, .. }))
                        .collect::<Vec<_>>();
                    let helper = method
                        .as_str()
                        .strip_suffix("_url")
                        .map(|stem| format!("{stem}_path"))
                        .unwrap_or_else(|| method.as_str().to_string());
                    for (i, arg) in positional.iter().enumerate() {
                        let Some(seg) = segments.get(i) else { break };
                        // A String that can be nil (a nullable column read off a
                        // record that can be nil, `note.route_param`) is the same
                        // evidence: Rails writes either with `to_param`.
                        let arg_ty = arg.ty.as_ref().map(Ty::peel_nilable);
                        let string_record = matches!(arg_ty, Some(Ty::Class { id, .. }) if string_keyed.contains(id.0.as_str()));
                        if matches!(arg_ty, Some(Ty::Str)) || string_record {
                            out.entry(helper.clone()).or_default().insert(seg.clone());
                        }
                    }
                }
            }
            e.node.for_each_child(&mut |c| walk(c, helpers, string_keyed, out));
        }
        walk(e, helpers, &string_keyed, &mut out);
    };
    for_each_route_call_site(app, &mut collect);

    // `direct :name do |…| route_for :target, arg… end` — a call site
    // for `<target>_path` that no walk above reaches, because it lives
    // in `config/routes.rb` and names its target with a SYMBOL rather
    // than calling the helper.
    //
    // campfire's is the whole reason this arm exists:
    //
    //     direct :fresh_user_avatar do |user, options|
    //       route_for :user_avatar, user.avatar_token, v: …
    //     end
    //
    // `avatar_token` is a `signed_id`, so `user_avatar_path`'s `user_id`
    // segment is a String — and this is its ONLY filling call site. The
    // controller agrees: `User.from_avatar_token(params[:user_id])`.
    // Left unread, the segment kept its name-based Integer default and
    // spinel refused the build on a signature contradicting the one call
    // that fills it.
    //
    // The argument types come from `Analyzer::type_direct_helper_bodies`,
    // which types these bodies with the block parameters seeded from the
    // helper's own call sites — without it every node here is `ty: None`
    // and this walk finds nothing.
    for helper in &app.routes.direct_helpers {
        route_for_string_segments(&helper.body, helper.params.last(), helpers, &string_keyed, &mut out);
    }
    out
}

/// Record the segments a `route_for :target, arg…` fills with a String
/// (or a record whose `to_param` is one). Reads the node as
/// `direct::rewrite_route_for` does: the symbol, or each route an
/// interpolated name can spell with exactly that many segments, names
/// the target; the trailing keyword hash or forwarded `options` is
/// never a segment.
fn route_for_string_segments(
    e: &Expr,
    options: Option<&Symbol>,
    helpers: &crate::det::HashMap<String, (Vec<String>, usize)>,
    string_keyed: &crate::det::HashSet<String>,
    out: &mut crate::det::HashMap<String, crate::det::HashSet<String>>,
) {
    if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
        if method.as_str() == "route_for" && !args.is_empty() {
            let (positional, _, _) = direct::route_for_arguments(&args[1..], options);
            let targets: Vec<String> = match &*args[0].node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value: target } } => {
                    vec![format!("{}_path", target.as_str())]
                }
                ExprNode::Lit { value: crate::expr::Literal::Str { value: target } } => vec![format!("{target}_path")],
                ExprNode::StringInterp { parts } => helpers
                    .iter()
                    .filter(|(name, (segments, required))| {
                        (*required..=segments.len()).contains(&positional.len())
                            && name.strip_suffix("_path").is_some_and(|n| direct::spells(parts, n))
                    })
                    .map(|(name, _)| name.clone())
                    .collect(),
                _ => Vec::new(),
            };
            // A record (or a union of them) any of whose models renders a
            // String `to_param`: the rewrite sends it `to_param`.
            let string_record = |ty: Option<&Ty>| {
                let keyed = |t: &Ty| matches!(t, Ty::Class { id, .. } if string_keyed.contains(id.0.as_str()));
                match ty {
                    Some(Ty::Union { variants }) => variants.iter().any(keyed),
                    Some(t) => keyed(t),
                    None => false,
                }
            };
            for helper in targets {
                let Some((segments, _)) = helpers.get(&helper) else { continue };
                for (i, arg) in positional.iter().enumerate() {
                    let Some(seg) = segments.get(i) else { break };
                    if matches!(arg.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Str)) || string_record(arg.ty.as_ref()) {
                        out.entry(helper.clone()).or_default().insert(seg.clone());
                    }
                }
            }
        }
    }
    e.node.for_each_child(&mut |c| route_for_string_segments(c, options, helpers, string_keyed, out));
}

fn query_param_demand(
    app: &App,
    helpers: &crate::det::HashMap<String, (Vec<String>, usize)>,
) -> crate::det::HashMap<String, Vec<QueryKey>> {
    // Per key: (every site passes an Array, every site passes a Hash).
    type Demand = crate::det::HashMap<String, std::collections::BTreeMap<String, (bool, bool)>>;
    type Records = crate::det::HashMap<(String, String), bool>;
    let models: crate::det::HashMap<String, bool> = app
        .models
        .iter()
        .map(|m| {
            let slug = m.body.iter().any(|item| matches!(
                item,
                crate::dialect::ModelBodyItem::Method { method, .. }
                    if method.name.as_str() == "to_param"
            ));
            (m.name.0.as_str().to_string(), slug)
        })
        .collect();
    let mut out: Demand = Default::default();
    let mut records: Records = Default::default();
    let mut collect = |e: &Expr| {
        fn walk(
            e: &Expr,
            helpers: &crate::det::HashMap<String, (Vec<String>, usize)>,
            out: &mut Demand,
            models: &crate::det::HashMap<String, bool>,
            records: &mut Records,
        ) {
            if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
                if let Some((segments, required)) = helpers.get(method.as_str()) {
                    if let Some(last) = args.last() {
                        // A call that does not fill the helper's required
                        // segments is not a query call — lobsters writes
                        // `user_path(:user => name)` against `/u/:username`,
                        // which names no segment and supplies none either.
                        // Rails raises on it; adding a `user:` keyword
                        // would only change WHICH error it is, on a page
                        // that renders (a junk URL) today.
                        if args.len() - 1 < *required {
                            e.node.for_each_child(&mut |c| walk(c, helpers, out, models, records));
                            return;
                        }
                        if let ExprNode::Hash { entries, kwargs: true } = &*last.node {
                            for (k, v) in entries {
                                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node
                                else {
                                    continue;
                                };
                                let key = key.as_str();
                                if is_non_query_option(key)
                                    || segments.iter().any(|s| s.as_str() == key)
                                {
                                    continue;
                                }
                                // An Array value renders as `k[]=a&k[]=b`
                                // in Rails (lobsters/campfire both write
                                // one), which is why the key carries
                                // whether every site passes one — the
                                // helper needs a different parameter TYPE
                                // and a different rendering, not just a
                                // different value.
                                let is_array = matches!(&*v.node, ExprNode::Array { .. });
                                // A Hash only one level deep: a nested Hash or
                                // Array value would need `to_query`'s recursion,
                                // whether written there or held in a variable.
                                let is_hash = matches!(&*v.node, ExprNode::Hash { entries, kwargs: false }
                                    if entries.iter().all(|(k, v)| {
                                        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } })
                                            && !matches!(&*v.node, ExprNode::Hash { .. } | ExprNode::Array { .. })
                                            && !matches!(v.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Hash { .. } | Ty::Array { .. }))
                                    }));
                                let helper = method
                                    .as_str()
                                    .strip_suffix("_url")
                                    .map(|stem| format!("{stem}_path"))
                                    .unwrap_or_else(|| method.as_str().to_string());
                                let helper_key = helper.clone();
                                let seen = out
                                    .entry(helper)
                                    .or_default()
                                    .entry(key.to_string())
                                    .or_insert((is_array, is_hash));
                                // Any scalar site demotes the key: see
                                // `QueryKey`.
                                *seen = (seen.0 && is_array, seen.1 && is_hash);
                                if let Some(slug) = record_model_slug(v, models) {
                                    records.insert((helper_key.clone(), key.to_string()), slug);
                                }
                            }
                        }
                    }
                }
            }
            e.node.for_each_child(&mut |c| walk(c, helpers, out, models, records));
        }
        walk(e, helpers, &mut out, &models, &mut records);
    };
    for_each_route_call_site(app, &mut collect);
    out.into_iter()
        .map(|(helper, keys)| {
            (
                helper.clone(),
                keys.into_iter()
                    .map(|(name, (array, hash))| QueryKey {
                        anchor: name == "anchor",
                        record_slug: records.get(&(helper.clone(), name.clone())).copied(),
                        name,
                        array,
                        hash,
                    })
                    .collect(),
            )
        })
        .collect()
}

/// Reports each Array, Hash or record under a query option that its helper would write as `to_s` text.
fn report_unrendered_containers(
    app: &App,
    helpers: &crate::det::HashMap<String, (Vec<String>, usize)>,
    query_keys: &crate::det::HashMap<String, Vec<QueryKey>>,
    target: &str,
) {
    fn container(v: &Expr) -> bool {
        matches!(&*v.node, ExprNode::Array { .. } | ExprNode::Hash { .. })
            || matches!(v.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Array { .. } | Ty::Hash { .. }))
    }
    fn walk(e: &Expr, visit: &mut dyn FnMut(&str, &Expr, &Expr)) {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node
            && let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node)
        {
            entries.iter().for_each(|(k, v)| visit(method.as_str(), k, v));
        }
        e.node.for_each_child(&mut |c| walk(c, visit));
    }
    let record = |v: &Expr| matches!(v.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if app.models.iter().any(|m| m.name == *id));
    let mut visit = |method: &str, k: &Expr, v: &Expr| {
        let ExprNode::Lit { value: Literal::Sym { value: name } } = &*k.node else { return };
        if !helpers.contains_key(method) {
            return;
        }
        let helper = method.strip_suffix("_url").map_or_else(|| method.to_string(), |stem| format!("{stem}_path"));
        let Some(key) = query_keys.get(&helper).and_then(|keys| keys.iter().find(|q| q.name == name.as_str())) else { return };
        let rendered = match &*v.node {
            ExprNode::Array { elements, .. } if key.array => !elements.iter().any(|e| container(e) || record(e)),
            ExprNode::Hash { entries, .. } if key.hash => !entries.iter().any(|(_, v)| record(v)),
            _ => !container(v),
        };
        if !rendered {
            crate::emit::diagnostics::report_unsupported(
                v.span,
                target,
                "route query option",
                format!("`{method}({name}:)`: an Array or Hash renders only when every call writes it as a literal of scalars"),
            );
        }
    };
    for_each_route_call_site(app, &mut |e| walk(e, &mut visit));
}

/// A query-option value that is a model record: by its analyzed type,
/// or — for a view body, whose args reach here untyped — by the naming
/// convention the call-site pass also reads (`@user`, `@showing_user`:
/// the name, or its `_<model>` suffix, is a model's). Answers whether
/// that model overrides `to_param`.
fn record_model_slug(v: &Expr, models: &crate::det::HashMap<String, bool>) -> Option<bool> {
    if let Some(crate::ty::Ty::Class { id, .. }) = v.ty.as_ref().map(crate::ty::Ty::peel_nilable) {
        if let Some(slug) = models.get(id.0.as_str()) {
            return Some(*slug);
        }
    }
    let name = match &*v.node {
        ExprNode::Ivar { name } | ExprNode::Var { name, .. } => name.as_str(),
        _ => return None,
    };
    let segs: Vec<&str> = name.trim_start_matches('@').split('_').collect();
    (0..segs.len())
        .map(|i| crate::naming::camelize(&segs[i..].join("_")))
        .find_map(|camel| models.get(&camel).copied())
}

/// The `(route, format)` pairs a call site asked for, as
/// `<as_name>_<ext>_path` -> `(as_name, ext)`.
///
/// `lower::route_format_suffix` has already rewritten
/// `x_path(…, format: :json)` to `x_json_path(…)`, so the demand is
/// readable straight off the call sites — the same survey shape
/// `query_param_demand` uses, and for the same reason: the generator
/// takes an `&App`, not a channel from the earlier pass.
///
/// MONOMORPHIZED rather than a `format:` parameter on the base helper.
/// Rust and Go have no default arguments, so widening one shared
/// signature charges every caller for the handful that asked; and the
/// concat form it replaced (`x_path(…) + ".json"`) put the extension
/// after the QUERY STRING, which is a different URL. A function per pair
/// costs nothing to the callers that never mention a format.
fn format_variant_demand(
    app: &App,
    declared: &crate::det::HashSet<String>,
) -> std::collections::BTreeMap<String, (String, String)> {
    let mut out: std::collections::BTreeMap<String, (String, String)> = Default::default();
    // `<as_name>` for every named route, longest first: `story_path` and
    // `story_comments_path` both end in `_path`, and a name must split
    // against the LONGEST route name it starts with or `story_comments`
    // reads as route `story` with format `comments`.
    let mut names: Vec<String> =
        flatten_routes_for_helpers(app).into_iter().filter(|r| r.named).map(|r| r.as_name).collect();
    names.sort();
    names.dedup();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let mut collect = |e: &Expr| {
        fn walk(
            e: &Expr,
            names: &[String],
            declared: &crate::det::HashSet<String>,
            out: &mut std::collections::BTreeMap<String, (String, String)>,
        ) {
            // Only a call the `format:` lowering renamed. Any other
            // `<route>_<word>_url` is the app's own method (`widget_from_url`
            // in a class that defines it), or no helper at all in Rails.
            if let ExprNode::Send { recv: None, method, .. } = &*e.node
                && e.decisions & crate::expr::FORMAT_VARIANT_CALL != 0
            {
                let raw = method.as_str();
                if let Some(stem) = raw.strip_suffix("_path").or_else(|| raw.strip_suffix("_url")) {
                    // A real helper of that name wins — never shadow a
                    // route the app actually declared.
                    if !declared.contains(&format!("{stem}_path")) {
                        for n in names {
                            if let Some(ext) = stem.strip_prefix(n.as_str()).and_then(|r| r.strip_prefix('_')) {
                                if !ext.is_empty()
                                    && ext.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                                {
                                    out.insert(
                                        format!("{stem}_path"),
                                        (n.clone(), ext.to_string()),
                                    );
                                }
                                break;
                            }
                        }
                    }
                }
            }
            e.node.for_each_child(&mut |c| walk(c, names, declared, out));
        }
        walk(e, &names, declared, &mut out);
    };
    for_each_route_call_site(app, &mut collect);
    out
}

/// Every body a route helper can be called from. `for_each_hook_body_ref`
/// covers models/controllers/library classes, views carry most URL calls
/// — and TEST bodies call them too, which is where campfire's
/// `room_messages_url(@room, format: :turbo_stream)` lives. A test that
/// the emit ships is a call site like any other; leaving it out of the
/// survey means the helper it calls is built without the parameter it
/// needs, and the test fails on arity.
pub(crate) fn for_each_route_call_site(app: &App, f: &mut impl FnMut(&Expr)) {
    crate::lower::for_each_hook_body_ref(app, f);
    for view in &app.views {
        f(&view.body);
    }
    for tm in &app.test_modules {
        if let Some(setup) = &tm.setup {
            f(setup);
        }
        for t in &tm.tests {
            f(&t.body);
        }
        for m in &tm.helpers {
            f(&m.body);
        }
    }
}

/// Not `var_ref`: it types by name, a String for most keys, and the targets spell `empty?`, `keys` and `[]` by type.
fn container_ref(key: &QueryKey) -> Expr {
    let ty = if key.array {
        Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }
    } else {
        Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) }
    };
    with_ty(var_ref(&key.name), ty)
}

/// Append `?k=v&k2=v2` for the query keys this helper accepts, skipping
/// each one the caller left `nil`.
///
/// Built as ONE expression rather than statements: each key contributes
/// a conditional whose separator is `?` when every earlier key was also
/// omitted and `&` otherwise, so any subset of the keys renders a
/// well-formed query string. Values go through the same `url_encode` the
/// view helpers use — a raw `q=` value carrying a space or `&` would
/// otherwise produce a URL that means something else.
fn append_query_string(path: Expr, keys: &[QueryKey], form: HelperForm) -> Expr {
    let cruby = form.cruby;
    let mut out = path;
    for (i, key) in keys.iter().enumerate() {
        // Not `var_ref`'s own type: an omitted key is nil, and a `nil?` on a non-nilable receiver folds to `false` on Rust.
        let is_nil = |k: &str| -> Expr {
            let var = var_ref(k);
            let ty = var.ty.clone().map(|t| Ty::Union { variants: vec![t, Ty::Nil].into() });
            with_ty(send_method(Expr { ty, ..var }, "nil?", Vec::new()), Ty::Bool)
        };
        // Rails renders nothing for an empty Hash or Array either — and on CRuby, any
        // mixed query key receiving an empty Array or Hash renders nothing too.
        let omitted = |k: &QueryKey| -> Expr {
            if k.hash || (k.array && !cruby) {
                let empty = with_ty(send_method(container_ref(k), "empty?", Vec::new()), Ty::Bool);
                return with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp {
                            op: crate::expr::BoolOpKind::Or,
                            surface: Default::default(),
                            left: is_nil(&k.name),
                            right: empty,
                        },
                    ),
                    Ty::Bool,
                );
            }
            if cruby {
                let is_arr = with_ty(
                    send_method(
                        var_ref(&k.name),
                        "is_a?",
                        vec![Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Array")] })],
                    ),
                    Ty::Bool,
                );
                let is_hash = with_ty(
                    send_method(
                        var_ref(&k.name),
                        "is_a?",
                        vec![Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Hash")] })],
                    ),
                    Ty::Bool,
                );
                let is_container = with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp {
                            op: crate::expr::BoolOpKind::Or,
                            surface: Default::default(),
                            left: is_arr,
                            right: is_hash,
                        },
                    ),
                    Ty::Bool,
                );
                let empty_container = with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp {
                            op: crate::expr::BoolOpKind::And,
                            surface: Default::default(),
                            left: is_container,
                            right: with_ty(send_method(var_ref(&k.name), "empty?", Vec::new()), Ty::Bool),
                        },
                    ),
                    Ty::Bool,
                );
                return with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp {
                            op: crate::expr::BoolOpKind::Or,
                            surface: Default::default(),
                            left: is_nil(&k.name),
                            right: empty_container,
                        },
                    ),
                    Ty::Bool,
                );
            }
            is_nil(&k.name)
        };
        let key_name = key.name.as_str();
        // `?` only while nothing earlier was rendered. The first key
        // needs no test — nothing can precede it.
        let separator = if i == 0 {
            None
        } else {
            Some({
            let mut cond = omitted(&keys[0]);
            for earlier in &keys[1..i] {
                cond = Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::And,
                        surface: Default::default(),
                        left: cond,
                        right: omitted(earlier),
                    },
                );
            }
            with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond,
                        then_branch: lit_str("?".to_string()),
                        else_branch: lit_str("&".to_string()),
                    },
                ),
                Ty::Str,
            )
            })
        };
        let url_encode = |value: Expr| -> Expr {
            with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            Span::synthetic(),
                            ExprNode::Const {
                                path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")],
                            },
                        )),
                        method: Symbol::from("url_encode"),
                        args: vec![with_ty(send_method(value, "to_s", Vec::new()), Ty::Str)],
                        block: None,
                        parenthesized: true,
                    },
                ),
                Ty::Str,
            )
        };
        // Rails renders an Array option as one `k[]=v` pair per
        // element, percent-encoding the brackets. Built with
        // `map { … }.join("&")` rather than a loop: the same
        // records-to-strings shape the association `_ids` reader uses,
        // and the one every target compiles (a `while` over an index
        // does not survive the block-free targets).
        let pair = if key.array {
            let elem = Symbol::from("rh_query_value");
            let element = Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: crate::ident::VarId(0), name: elem.clone() },
            );
            let element = if form.boxed_for.is_some() { with_ty(element, Ty::Untyped) } else { element };
            let value = url_encode(element.clone());
            // CRuby, where an empty Array was omitted above, writes the
            // key before the first value and in the separator, not in a
            // String per element.
            let pair_key = format!("{key_name}%5B%5D=");
            let (body, lead, between) = if cruby {
                (value, pair_key.clone(), format!("&{pair_key}"))
            } else if form.boxed_for.is_some() {
                let pair = with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::If {
                            cond: with_ty(send_method(element, "nil?", Vec::new()), Ty::Bool),
                            then_branch: lit_str(format!("{key_name}%5B%5D")),
                            else_branch: with_ty(send_method(lit_str(pair_key), "+", vec![value]), Ty::Str),
                        },
                    ),
                    Ty::Str,
                );
                (pair, String::new(), "&".to_string())
            } else {
                (send_method(lit_str(pair_key), "+", vec![value]), String::new(), "&".to_string())
            };
            let mapped = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(container_ref(key)),
                    method: Symbol::from("map"),
                    args: Vec::new(),
                    block: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
                            params: vec![elem],
                            block_param: None,
                            block_locals: Vec::new(),
                            body,
                            block_style: crate::expr::BlockStyle::Brace,
                        },
                    )),
                    parenthesized: false,
                },
            );
            let mapped = with_ty(mapped, Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
            let joined = send_method(mapped, "join", vec![lit_str(between)]);
            let mut parts: Vec<InterpPart> = Vec::new();
            match separator {
                None => parts.push(InterpPart::Text { value: format!("?{lead}") }),
                Some(sep) => {
                    parts.push(InterpPart::Expr { expr: sep });
                    if !lead.is_empty() {
                        parts.push(InterpPart::Text { value: lead });
                    }
                }
            }
            parts.push(InterpPart::Expr { expr: joined });
            with_ty(Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }), Ty::Str)
        } else if key.hash {
            // `Hash#to_query`: `k[sub]=v` per entry, a nil value as a
            // bare `k[sub]`, and the pairs sorted. Over `keys`, with a
            // one-parameter block like the Array form: a two-parameter
            // `map` is refused by the Python emit.
            let sub = Symbol::from("rh_query_key");
            let var = |name: &Symbol| Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
            let value = || with_ty(send_method(container_ref(key), "[]", vec![with_ty(var(&sub), Ty::Sym)]), Ty::Untyped);
            let assigned = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: with_ty(send_method(value(), "nil?", Vec::new()), Ty::Bool),
                        then_branch: lit_str(String::new()),
                        else_branch: with_ty(send_method(lit_str("=".to_string()), "+", vec![url_encode(value())]), Ty::Str),
                    },
                ),
                Ty::Str,
            );
            let named = with_ty(send_method(lit_str(format!("{key_name}%5B")), "+", vec![url_encode(with_ty(var(&sub), Ty::Sym))]), Ty::Str);
            let named = with_ty(send_method(named, "+", vec![lit_str("%5D".to_string())]), Ty::Str);
            let body = with_ty(send_method(named, "+", vec![assigned]), Ty::Str);
            let mapped = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(send_method(container_ref(key), "keys", Vec::new()), Ty::Array { elem: std::sync::Arc::new(Ty::Sym) })),
                    method: Symbol::from("map"),
                    args: Vec::new(),
                    block: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
                            params: vec![sub],
                            block_param: None,
                            block_locals: Vec::new(),
                            body,
                            block_style: crate::expr::BlockStyle::Brace,
                        },
                    )),
                    parenthesized: false,
                },
            );
            // Typed, so each target maps `sort`/`join` as an Array's: Python's `list.sort()` answers None.
            let pairs_ty = || Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
            let mapped = with_ty(mapped, pairs_ty());
            let sorted = with_ty(send_method(mapped, "sort", Vec::new()), pairs_ty());
            let joined = send_method(sorted, "join", vec![lit_str("&".to_string())]);
            let mut parts: Vec<InterpPart> = Vec::new();
            match separator {
                None => parts.push(InterpPart::Text { value: "?".to_string() }),
                Some(sep) => parts.push(InterpPart::Expr { expr: sep }),
            }
            parts.push(InterpPart::Expr { expr: joined });
            with_ty(Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }), Ty::Str)
        } else if cruby {
            // Mixed scalar/Array/Hash query keys delegate to
            // `ActionView::ViewHelpers.to_query_value(name, value)` on CRuby
            // so `loop: [1, 2]` renders `loop%5B%5D=1&loop%5B%5D=2` instead of
            // `loop=%5B1%2C+2%5D`.
            let rendered = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            Span::synthetic(),
                            ExprNode::Const {
                                path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")],
                            },
                        )),
                        method: Symbol::from("to_query_value"),
                        args: vec![lit_str(key_name.to_string()), var_ref(key_name)],
                        block: None,
                        parenthesized: true,
                    },
                ),
                Ty::Str,
            );
            let mut parts: Vec<InterpPart> = Vec::new();
            match separator {
                None => parts.push(InterpPart::Text { value: "?".to_string() }),
                Some(sep) => parts.push(InterpPart::Expr { expr: sep }),
            }
            parts.push(InterpPart::Expr { expr: rendered });
            with_ty(Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }), Ty::Str)
        } else {
            let mut parts: Vec<InterpPart> = Vec::new();
            match separator {
                None => parts.push(InterpPart::Text { value: format!("?{key_name}=") }),
                Some(sep) => {
                    parts.push(InterpPart::Expr { expr: sep });
                    parts.push(InterpPart::Text { value: format!("{key_name}=") });
                }
            }
            parts.push(InterpPart::Expr { expr: url_encode(var_ref(key_name)) });
            with_ty(Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }), Ty::Str)
        };
        let arm = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: omitted(key),
                    then_branch: lit_str(String::new()),
                    else_branch: pair,
                },
            ),
            Ty::Str,
        );
        out = with_ty(send_method(out, "+", vec![arm]), Ty::Str);
    }
    out
}

/// On CRuby, accept arbitrary extra keyword query options on every generated
/// route helper so dynamic callers and tests passing query keys unseen by the
/// static survey still work like Rails' route helpers.
///
/// When all preceding parameters are required positional parameters (~95% of
/// routes), append an optional positional `__rh_extra = nil` instead of
/// `**__rh_extra`: Ruby packs trailing keyword arguments into `__rh_extra` when
/// passed, and leaves `__rh_extra` as `nil` with zero `Hash` allocation when
/// omitted. When optional positional or explicit keyword parameters precede it,
/// keep `**__rh_extra` so argument binding stays exact, and skip calling
/// `_append_extra_query` when empty.
fn append_cruby_extra_query(
    path: Expr,
    params: &mut Vec<Param>,
    _query_sig: &mut Vec<crate::ty::Param>,
    handle_anchor: bool,
) -> Expr {
    let extra_sym = Symbol::from("__rh_extra");
    if params.iter().any(|p| p.name == extra_sym || (p.keyword && p.rest)) {
        return path;
    }
    let all_required_positional = params.iter().all(|p| !p.keyword && !p.rest && p.default.is_none());
    let span = Span::synthetic();
    if all_required_positional {
        params.push(Param {
            name: extra_sym.clone(),
            default: Some(Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil })),
            keyword: false,
            rest: false,
            forwarding: false,
            from_keyword: false,
            from_kwrest: false,
        });
    } else {
        params.push(Param {
            name: extra_sym.clone(),
            default: None,
            keyword: true,
            rest: true,
            forwarding: false,
            from_keyword: false,
            from_kwrest: false,
        });
    }
    let path_sym = Symbol::from("__rh_path");
    let path_var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: path_sym.clone() });
    let extra_var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: extra_sym });
    let bind_path = Expr::new(
        span,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: path_sym },
            value: path,
        },
    );
    let skip_cond = if all_required_positional {
        let is_nil = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(extra_var.clone()),
                method: Symbol::from("nil?"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let is_hash = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(extra_var.clone()),
                method: Symbol::from("is_a?"),
                args: vec![Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] })],
                block: None,
                parenthesized: true,
            },
        );
        let is_empty = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(extra_var.clone()),
                method: Symbol::from("empty?"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let empty_hash = Expr::new(
            span,
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: is_hash,
                right: is_empty,
            },
        );
        Expr::new(
            span,
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: is_nil,
                right: empty_hash,
            },
        )
    } else {
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(extra_var.clone()),
                method: Symbol::from("empty?"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let append_call = with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    span,
                    ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
                )),
                method: Symbol::from("_append_extra_query"),
                args: vec![
                    path_var.clone(),
                    extra_var,
                    Expr::new(
                        span,
                        ExprNode::Lit { value: crate::expr::Literal::Bool { value: handle_anchor } },
                    ),
                ],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Str,
    );
    let apply_script_call = with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    span,
                    ExprNode::Const { path: vec![Symbol::from("RouteHelpers")] },
                )),
                method: Symbol::from("_apply_script_name"),
                args: vec![path_var.clone()],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Str,
    );
    let choose = with_ty(
        Expr::new(
            span,
            ExprNode::If {
                cond: skip_cond,
                then_branch: apply_script_call,
                else_branch: append_call,
            },
        ),
        Ty::Str,
    );
    with_ty(Expr::new(span, ExprNode::Seq { exprs: vec![bind_path, choose] }), Ty::Str)
}

/// Append `#tag` for the `anchor:` a call site passes, skipping it when
/// the caller left it `nil`.
///
/// Last, after the query string: that is the order `path_for` builds a
/// path in (`add_params`, then `add_anchor`), and an anchor ahead of a
/// `?` would put the query INSIDE the fragment.
fn append_anchor(path: Expr, name: &str) -> Expr {
    let escaped = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Const {
                    path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")],
                },
            )),
            method: Symbol::from("escape_fragment"),
            args: vec![send_method(var_ref(name), "to_s", Vec::new())],
            block: None,
            parenthesized: true,
        },
    );
    let frag = Expr::new(
        Span::synthetic(),
        ExprNode::StringInterp {
            parts: vec![
                InterpPart::Text { value: "#".to_string() },
                InterpPart::Expr { expr: escaped },
            ],
        },
    );
    let arm = Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: send_method(var_ref(name), "nil?", Vec::new()),
            then_branch: lit_str(String::new()),
            else_branch: frag,
        },
    );
    send_method(path, "+", vec![arm])
}

fn send_method(recv: Expr, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: true,
        },
    )
}

/// `id`-shape params (`id`, `<x>_id`) are integer; everything else is
/// a string. Matches the existing emitter convention — EXCEPT when
/// the route's model overrides `to_param` (`slug_id`): Rails fills
/// the segment from the override's (string) value, so the helper
/// takes a String.
/// `user_ids` -> `user_id`, so `param_ty`'s name-based rule sees the
/// shape it knows. Anything not plural is its own singular.
fn singular_key(name: &str) -> &str {
    name.strip_suffix('s').unwrap_or(name)
}

fn param_ty(name: &str, slug_id: bool) -> Ty {
    if name == "id" || name.ends_with("_id") {
        if slug_id { Ty::Str } else { Ty::Int }
    } else {
        Ty::Str
    }
}

/// Walk the path template and build a `StringInterp` expression with
/// literal text segments and `Var` substitutions for `:param`s. A
/// param-less path collapses to a plain `Lit::Str`.
fn build_path_expr(
    path: &str,
    path_params: &[String],
    slug_params: &crate::det::HashSet<String>,
) -> Expr {
    if path_params.is_empty() {
        return lit_str(path.to_string());
    }
    let mut parts: Vec<InterpPart> = Vec::new();
    let mut buf = String::new();
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        // `:name` is a segment, `*name` a glob (the rest of the path).
        if c == ':' || c == '*' {
            // Read identifier
            let mut ident = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_alphanumeric() || nc == '_' {
                    ident.push(nc);
                    chars.next();
                } else {
                    break;
                }
            }
            if !ident.is_empty() && path_params.iter().any(|p| p == &ident) {
                if !buf.is_empty() {
                    parts.push(InterpPart::Text { value: std::mem::take(&mut buf) });
                }
                parts.push(InterpPart::Expr {
                    expr: segment_value(var_ref_slug(&ident, slug_params.contains(&ident)), c == '*'),
                });
            } else {
                buf.push(c);
                buf.push_str(&ident);
            }
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        parts.push(InterpPart::Text { value: buf });
    }
    with_ty(
        Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }),
        Ty::Str,
    )
}

/// Build a path expr for a route with Rails optional groups: the always
/// present segments render unconditionally, and each optional segment
/// renders only when its param is non-nil, wherever in the path the group
/// sits. `/top(/:length(/page/:page))` →
/// `"/top" + (length.nil? ? "" : "/#{length}")
///        + (page.nil?   ? "" : "/page/#{page}")`;
/// `(/:locale)/cart` → `(locale.nil? ? "" : "/#{locale}") + "/cart"`.
///
/// `shortest` is the path with every group dropped; a segment of `path`
/// the shortest lacks is optional. Without it (a hand-built route), the
/// params from `seg_params[required..]` mark the optional segments and a
/// literal after one stays with its group. A group's literal segments
/// stay with the param they precede, so `top_path()` is `"/top"`, not
/// `"/top/"`.
fn build_optional_path_expr(
    path: &str,
    shortest: Option<&str>,
    seg_params: &[String],
    required: usize,
    slug_params: &crate::det::HashSet<String>,
) -> Expr {
    let optional: crate::det::HashSet<&str> =
        seg_params[required.min(seg_params.len())..].iter().map(|s| s.as_str()).collect();
    let segments: Vec<&str> = path.split('/').collect();
    let kept: Vec<&str> = shortest.map(|s| s.split('/').collect()).unwrap_or_default();
    // A segment's text as parts: literal text and the params it names.
    let segment_parts = |segment: &str, slash: bool| -> (Vec<InterpPart>, Option<String>) {
        let mut parts: Vec<InterpPart> =
            vec![InterpPart::Text { value: if slash { "/" } else { "" }.to_string() }];
        let mut first_optional = None;
        let mut buf = String::new();
        let mut chars = segment.chars().peekable();
        while let Some(c) = chars.next() {
            if c != ':' && c != '*' {
                buf.push(c);
                continue;
            }
            let mut ident = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_alphanumeric() || nc == '_' {
                    ident.push(nc);
                    chars.next();
                } else {
                    break;
                }
            }
            if !seg_params.iter().any(|p| p == &ident) {
                buf.push(c);
                buf.push_str(&ident);
                continue;
            }
            match parts.last_mut() {
                Some(InterpPart::Text { value }) => value.push_str(&buf),
                _ if !buf.is_empty() => parts.push(InterpPart::Text { value: buf.clone() }),
                _ => {}
            }
            buf.clear();
            if optional.contains(ident.as_str()) && first_optional.is_none() {
                first_optional = Some(ident.clone());
            }
            parts.push(InterpPart::Expr { expr: segment_value(var_ref_slug(&ident, slug_params.contains(&ident)), c == '*') });
        }
        if !buf.is_empty() {
            match parts.last_mut() {
                Some(InterpPart::Text { value }) => value.push_str(&buf),
                _ => parts.push(InterpPart::Text { value: buf }),
            }
        }
        (parts, first_optional)
    };
    // The path as an ordered list: text that always renders, and the
    // segments that render only when their param is present.
    enum Piece {
        Always(Vec<InterpPart>),
        When(String, Vec<InterpPart>),
    }
    let mut pieces: Vec<Piece> = Vec::new();
    let mut pending: Vec<InterpPart> = Vec::new();
    let mut next_kept = 0usize;
    for (i, segment) in segments.iter().enumerate() {
        if i == 0 && segment.is_empty() {
            // The path's leading slash; every segment brings its own.
            next_kept = usize::from(!kept.is_empty());
            continue;
        }
        // A group inside a segment (`web-pixel-:id@:v(~:glue)`): the
        // shortest segment is the always-present head, the rest the group.
        if let Some(head) = kept.get(next_kept).filter(|head| {
            !head.is_empty() && head.len() < segment.len() && segment.starts_with(**head)
        }) {
            let (head_parts, _) = segment_parts(head, true);
            let (tail_parts, tail_param) = segment_parts(&segment[head.len()..], false);
            next_kept += 1;
            match pieces.last_mut() {
                Some(Piece::Always(before)) => {
                    before.extend(head_parts);
                    merge_adjacent_text(before);
                }
                _ => pieces.push(Piece::Always(head_parts)),
            }
            match tail_param {
                Some(param) => pieces.push(Piece::When(param, tail_parts)),
                None => pending.extend(tail_parts),
            }
            continue;
        }
        let (parts, first_optional) = segment_parts(segment, true);
        let in_shortest = match shortest {
            Some(_) => {
                let hit = kept.get(next_kept) == Some(segment);
                if hit {
                    next_kept += 1;
                }
                hit
            }
            None => first_optional.is_none() && pending.is_empty() && !optional_ahead(&segments[i..], &optional),
        };
        if in_shortest {
            match pieces.last_mut() {
                Some(Piece::Always(before)) => {
                    before.extend(parts);
                    merge_adjacent_text(before);
                }
                _ => pieces.push(Piece::Always(parts)),
            }
            continue;
        }
        pending.extend(parts);
        if let Some(param) = first_optional {
            pieces.push(Piece::When(param, std::mem::take(&mut pending)));
        }
    }
    // A literal tail of an optional group (`(/:id/edit)`) stays with
    // the group's last param.
    if !pending.is_empty() {
        if let Some(Piece::When(_, chunk)) =
            pieces.iter_mut().rev().find(|p| matches!(p, Piece::When(..)))
        {
            chunk.extend(pending);
        }
    }
    let rooted = !pieces.iter().any(|p| matches!(p, Piece::Always(_)));
    let slash_stays = rooted && pieces.iter().skip(1).all(|p| matches!(p, Piece::When(_, parts) if matches!(&parts[0], InterpPart::Text { value } if value == "/")));
    let mut first = true;
    let mut result: Option<Expr> = None;
    for piece in pieces {
        let expr = match piece {
            Piece::Always(parts) => parts_to_expr(parts),
            Piece::When(pname, chunk) => {
                // `<param>.nil? ? "" : "<segment>"`
                let cond = with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(var_ref(&pname)),
                            method: Symbol::from("nil?"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    ),
                    Ty::Bool,
                );
                // `ActionDispatch`'s `normalize_path` keeps the leading `/` outside the first group.
                let absent = if slash_stays && first { "/" } else { "" };
                first = false;
                with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::If {
                            cond,
                            then_branch: lit_str(absent.to_string()),
                            else_branch: parts_to_expr(chunk),
                        },
                    ),
                    Ty::Str,
                )
            }
        };
        result = Some(match result {
            None => expr,
            Some(left) => with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(left),
                        method: Symbol::from("+"),
                        args: vec![expr],
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Str,
            ),
        });
    }
    result.unwrap_or_else(|| lit_str("/".to_string()))
}

/// Join neighbouring literal parts so `"/a" + "/b"` renders as `"/a/b"`.
fn merge_adjacent_text(parts: &mut Vec<InterpPart>) {
    let mut merged: Vec<InterpPart> = Vec::with_capacity(parts.len());
    for part in parts.drain(..) {
        match (merged.last_mut(), part) {
            (Some(InterpPart::Text { value: before }), InterpPart::Text { value }) => {
                before.push_str(&value);
            }
            (_, part) => merged.push(part),
        }
    }
    *parts = merged;
}

/// Does any later segment of the path name an optional param? Without a
/// shortest variant this is the only signal a literal belongs to an
/// optional group: it sits before an optional param, in its run.
fn optional_ahead(rest: &[&str], optional: &crate::det::HashSet<&str>) -> bool {
    rest.iter().any(|seg| {
        seg.split([':', '*']).skip(1).any(|tail| {
            let ident: String =
                tail.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            optional.contains(ident.as_str())
        })
    })
}

/// Collapse `InterpPart`s to an expr: empty → `""`, a lone text →
/// `Lit::Str`, otherwise a `StringInterp` typed `Str`.
fn parts_to_expr(parts: Vec<InterpPart>) -> Expr {
    match parts.as_slice() {
        [] => lit_str(String::new()),
        [InterpPart::Text { value }] => lit_str(value.clone()),
        _ => with_ty(
            Expr::new(Span::synthetic(), ExprNode::StringInterp { parts }),
            Ty::Str,
        ),
    }
}

/// Does any call site hand a route helper one positional argument more
/// than its route has segments, with something that is not a keyword
/// hash? That is an erased `**splat`: `ingest_hash_literal` rewrites a
/// double splat into the merge chain it is defined to be, which drops
/// the `kwargs` flag, so by the time a lowering runs `f(**h)` and
/// `f(h)` are the same tree (see `lower::kwsplat`, which recovers the
/// same shape for app methods). A route helper takes only segments
/// positionally, so an extra one could not have been written any other
/// way.
fn app_splats_into_a_route_helper(app: &App) -> bool {
    let shapes = crate::lower::routes::helper_id_segments(app);
    let mut found = false;
    let mut look = |e: &Expr| {
        if !found {
            found = expr_splats_into_a_route_helper(e, &shapes);
        }
    };
    for_each_route_call_site(app, &mut look);
    found
}

/// A view merging a runtime Hash into a url-options hash
/// (`{controller:, action:, page:}.merge(extra)`) — the view lowering
/// renders the merged keys through `query_suffix`.
fn app_merges_into_url_options(app: &App) -> bool {
    fn walk(e: &Expr) -> bool {
        if let ExprNode::Send { recv: Some(base), method, args, .. } = &*e.node {
            if method.as_str() == "merge" && args.len() == 1 {
                if let ExprNode::Hash { entries, .. } = &*base.node {
                    let named = |k: &str| {
                        entries.iter().any(|(key, _)| {
                            matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == k)
                        })
                    };
                    if named("controller") && named("action") {
                        return true;
                    }
                }
            }
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found {
                found = walk(c);
            }
        });
        found
    }
    app.views.iter().any(|v| walk(&v.body))
}

/// A view calling an optional-segment route helper (`top(/:length)`) with a
/// trailing non-keyword Hash or keyword splat in the optional slot —
/// `view_to_library::helpers::split_route_helper_query_arg` splits it into
/// `+ RouteHelpers.query_suffix(...)`.
fn view_splits_optional_route_query_hash(app: &App, funcs: &[LibraryFunction]) -> bool {
    let arities: crate::det::HashMap<&str, (usize, usize)> = funcs
        .iter()
        .filter(|f| f.name.as_str().ends_with("_path"))
        .map(|f| {
            let req = f.params.iter().filter(|p| !p.keyword && p.default.is_none() && !p.rest).count();
            let max = f.params.iter().filter(|p| !p.keyword && !p.rest).count();
            (f.name.as_str(), (req, max))
        })
        .filter(|(_, (req, max))| max > req)
        .collect();
    if arities.is_empty() {
        return false;
    }
    fn walk(e: &Expr, arities: &crate::det::HashMap<&str, (usize, usize)>) -> bool {
        if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
            let m = method.as_str();
            let path_name = if let Some(stem) = m.strip_suffix("_url") {
                format!("{stem}_path")
            } else {
                m.to_string()
            };
            if let Some(&(req, max)) = arities.get(path_name.as_str())
                && args.len() > req
                && args.len() <= max
                && let Some(last) = args.last()
            {
                let is_splat = matches!(&*last.node, ExprNode::KeywordSplat { .. });
                let is_hash_value = !matches!(&*last.node, ExprNode::Hash { kwargs: true, .. })
                    && (matches!(&*last.node, ExprNode::Hash { kwargs: false, .. })
                        || last
                            .ty
                            .as_ref()
                            .map(Ty::peel_nilable)
                            .is_some_and(|ty| matches!(ty, Ty::Hash { .. } | Ty::Record { .. })));
                if is_splat || is_hash_value {
                    return true;
                }
            }
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found {
                found = walk(c, arities);
            }
        });
        found
    }
    app.views.iter().any(|v| walk(&v.body, &arities))
}

fn expr_splats_into_a_route_helper(
    e: &Expr,
    shapes: &crate::det::HashMap<String, Vec<bool>>,
) -> bool {
    if let ExprNode::Send { recv: None, method, args, .. } = &*e.node {
        if crate::lower::controller_to_library::rewrites::route_helper_query_splat_index(
            method.as_str(),
            args,
            shapes,
        )
        .is_some()
        {
            return true;
        }
    }
    // A `params:` beside the host options a class's own `default_url_options` takes (`url_for_options_of`), which the
    // emit splits off later; on that class too (`ArticleLinks.article_url(…, params: …)`), which keeps its receiver.
    if let ExprNode::Send { recv, method, args, .. } = &*e.node
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::Const { .. }))
        && (method.as_str().ends_with("_url") || method.as_str().ends_with("_path") || recv.is_none())
        && matches!(args.last().map(|a| &*a.node), Some(ExprNode::Hash { entries, kwargs: true })
            if entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "params")))
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| {
        if !found {
            found = expr_splats_into_a_route_helper(c, shapes);
        }
    });
    found
}

/// ```ruby
/// def self.query_suffix(params)
///   query = ActionView::ViewHelpers.to_query(params)
///   query.empty? ? "" : "?" + query
/// end
/// ```
///
/// The rendering is `Hash#to_query`'s — nested Hashes as `a[b]`, Arrays
/// as `a[]`, pairs sorted, every key and value through the same
/// `url_encode` the named keys use — and it lives in the shared runtime
/// (`ViewHelpers.to_query`) rather than in this IR: a recursive walk
/// over untyped values is Ruby's to write, and this function is only
/// the `?` in front of it. A splatted key and a named one still render
/// identically, because Rails runs both through the same method.
fn build_query_suffix_helper(module_path: &[Symbol], optional_default: bool) -> LibraryFunction {
    let params_ref = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: Symbol::from("params") },
        ),
        Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) },
    );
    let call = |recv: Option<Expr>, m: &str, args: Vec<Expr>, ty: Ty| {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv,
                    method: Symbol::from(m),
                    args,
                    block: None,
                    parenthesized: true,
                },
            ),
            ty,
        )
    };
    let body = call(
        Some(Expr::new(
            Span::synthetic(),
            ExprNode::Const {
                path: vec![
                    Symbol::from("ActionView"),
                    Symbol::from("ViewHelpers"),
                ],
            },
        )),
        "route_query_suffix",
        vec![params_ref],
        Ty::Str,
    );
    let default = optional_default.then(|| {
        with_ty(
            Expr::new(Span::synthetic(), ExprNode::Hash { entries: Vec::new(), kwargs: false }),
            Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) },
        )
    });
    let mut sig = fn_sig(
        vec![(
            Symbol::from("params"),
            Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) },
        )],
        Ty::Str,
    );
    if optional_default
        && let Ty::Fn(ref mut f) = sig
        && let Some(p) = f.params.first_mut()
    {
        p.kind = crate::ty::ParamKind::Optional;
    }
    LibraryFunction {
        module_path: module_path.to_vec(),
        name: Symbol::from("query_suffix"),
        unsupported_formals: None,
        has_anonymous_block: false,
        params: vec![Param {
            name: Symbol::from("params"),
            default,
            keyword: false,
            rest: false,
            forwarding: false,
            from_keyword: false,
            from_kwrest: false,
        }],
        body,
        signature: Some(sig),
        effects: EffectSet::default(),
        is_async: false,
    }
}

fn var_ref(name: &str) -> Expr {
    var_ref_slug(name, false)
}

/// A path param's value as Rails writes it into the URL: through
/// `Journey::Router::Utils.escape_segment`, so `"a/b"` is `a%2Fb` and a
/// `?` or `#` stays inside the segment. A `*glob` param is the rest of
/// the path, so Rails takes `escape_path` for it and its `/`s stay.
/// An Integer id needs none.
fn segment_value(var: Expr, glob: bool) -> Expr {
    if matches!(var.ty, Some(Ty::Int)) {
        return var;
    }
    let span = var.span;
    let text = with_ty(
        Expr::new(span, ExprNode::Send { recv: Some(var), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false }),
        Ty::Str,
    );
    let (owner, method) = if glob {
        (vec![Symbol::from("ActionDispatch"), Symbol::from("Router")], "escape_path")
    } else {
        (vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")], "escape_segment")
    };
    let helpers = Expr::new(span, ExprNode::Const { path: owner });
    with_ty(
        Expr::new(span, ExprNode::Send {
            recv: Some(helpers),
            method: Symbol::from(method),
            args: vec![text],
            block: None,
            parenthesized: true,
        }),
        Ty::Str,
    )
}

fn var_ref_slug(name: &str, slug_id: bool) -> Expr {
    let sym = Symbol::from(name);
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: sym },
        ),
        param_ty(name, slug_id),
    )
}

