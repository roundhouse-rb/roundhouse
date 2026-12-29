//! Not qualified in each emitter, as the ruby family's calls are: a helper a template calls becomes one more view function (`App::helper_views`), which every target already writes.

use super::*;
use crate::build_target::BuildTarget;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::{Diagnostic, Severity};
use crate::ty::{FnTy, ParamKind, Ty};
use std::collections::BTreeMap;

const CONSTRUCT: &str = "app helper call";

// Not every helper a template may call: one Rails marks html-safe and `lower::markup_text` reads as text (`truncate`) would be escaped twice.
const FRAMEWORK: &[&str] = &["raise", "raw", "h", "tag", "content_tag", "link_to", "image_tag", "pluralize", "dom_id"];

fn runs_helpers(target: BuildTarget) -> bool {
    matches!(
        target,
        BuildTarget::Rust | BuildTarget::Typescript | BuildTarget::TypescriptWorker | BuildTarget::Go | BuildTarget::Python | BuildTarget::Crystal
    )
}

pub fn lower_for_target(app: &App, target: BuildTarget) -> Option<(App, Vec<Diagnostic>)> {
    if matches!(
        target,
        BuildTarget::Blog | BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel | BuildTarget::Roda | BuildTarget::Futamura
    ) || app.helper_method_index.is_empty()
    {
        return None;
    }
    let helpers = Helpers::of(app);
    if helpers.methods.is_empty() {
        return None;
    }
    let scopes = view_scopes(app);
    let spliced = form_wrapper_helpers(app);
    let mut called: Vec<(usize, Span, Symbol)> = Vec::new();
    for (i, view) in app.views.iter().enumerate() {
        calls(&view.body, &scopes[i], &mut |call, name| {
            let block = matches!(&*call.node, ExprNode::Send { block: Some(_), .. });
            if helpers.methods.contains_key(name) && !(block && spliced.contains_key(name.as_str())) {
                called.push((i, call.span, name.clone()));
            }
        });
    }
    if called.is_empty() {
        return None;
    }

    let mut refused: BTreeMap<Symbol, String> = BTreeMap::new();
    let mut reached: Vec<Symbol> = called.iter().map(|(_, _, name)| name.clone()).collect();
    let mut seen: HashSet<Symbol> = HashSet::default();
    let mut edges: Vec<(Symbol, Symbol)> = Vec::new();
    while let Some(name) = reached.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let (_, method) = helpers.methods[&name];
        if !runs_helpers(target) {
            refused.insert(name, "no app with one has been run on this target".to_string());
            continue;
        }
        if let Some(reason) = unsupported(app, &helpers, method, target) {
            refused.insert(name.clone(), reason);
        }
        calls(&method.body, &scope_of(method), &mut |_, callee| {
            if helpers.methods.contains_key(callee) {
                edges.push((name.clone(), callee.clone()));
                reached.push(callee.clone());
            }
        });
    }
    let mut names: Vec<Symbol> = seen.iter().cloned().collect();
    names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let targets = helpers.targets(app, &names, &mut refused);
    let mut lost = |body: &Expr, scope: &HashSet<Symbol>, template: bool| {
        lost_marks(app, &helpers, body, scope, template, false, &mut |name, reason| {
            refused.entry(name.clone()).or_insert_with(|| reason.to_string());
        });
    };
    for (view, scope) in app.views.iter().zip(&scopes) {
        lost(&view.body, scope, true);
    }
    for name in &names {
        let (_, method) = helpers.methods[name];
        lost(&method.body, &scope_of(method), false);
    }

    // Not one pass: a call that cannot be bound refuses its helper, which other calls may already name.
    let mut lowered;
    loop {
        spread(&edges, &mut refused);
        let before = refused.len();
        lowered = app.clone();
        lowered.helper_views.clear();
        let mut qualifier = Qualifier { helpers: &helpers, targets: &targets, spliced: &spliced, refused: &mut refused };
        for (view, scope) in lowered.views.iter_mut().zip(&scopes) {
            let jbuilder = view.jbuilder;
            qualifier.rewrite(&mut view.body, scope, jbuilder);
        }
        for name in &names {
            if qualifier.refused.contains_key(name) {
                continue;
            }
            let (_, method) = helpers.methods[name];
            let mut method = method.clone();
            let scope = scope_of(&method);
            qualifier.rewrite(&mut method.body, &scope, false);
            let (module, view) = &targets[name];
            method.receiver = MethodReceiver::Class;
            method.name = Symbol::from(view.as_str().rsplit('/').next().unwrap_or_default());
            required_positionals(&mut method);
            let safe = helpers.marked(app, name);
            if safe {
                let key = (module.0.as_str().to_string(), method.name.as_str().to_string(), true);
                lowered.html_safe_method_defs.insert(key.clone());
                lowered.html_safe_whole_defs.insert(key);
            }
            lowered.views.push(View {
                name: view.clone(),
                format: Symbol::from("html"),
                locals: crate::ty::Row::default(),
                body: method.body.clone(),
                strict_locals: None,
                analysis_only: false,
                broadcast_locals: Vec::new(),
                jbuilder: false,
            });
            lowered.helper_views.insert(view.clone(), method);
        }
        if refused.len() == before {
            let found = residue(&lowered, &targets);
            if found.is_empty() {
                let mixed_into = app.includers_of_modules();
                for lc in &mut lowered.library_classes {
                    // Not left in the module: TypeScript writes it too, and its bare calls do not compile.
                    if app.helper_modules.contains(&lc.name) && !mixed_into.contains_key(&lc.name) {
                        let class_name = lc.name.clone();
                        lc.retain_methods(|m| !(seen.contains(&m.name) && !refused.contains_key(&m.name) && helpers.methods[&m.name].0 == &class_name));
                    }
                }
                break;
            }
            refused.extend(found);
        }
    }

    let mut diagnostics = Vec::new();
    for (view, span, name) in called {
        let Some(reason) = refused.get(&name) else { continue };
        let mut d = Diagnostic::unsupported(
            span,
            Some(Symbol::from(target.as_str())),
            CONSTRUCT,
            format!("`{}` is `{}`'s: {reason}", name.as_str(), helpers.methods[&name].0.0.as_str()),
        );
        if app.unreachable_views.contains(&app.views[view].name) {
            d.severity = Severity::Warning;
        }
        diagnostics.push(d);
    }
    Some((lowered, diagnostics))
}

fn spread(edges: &[(Symbol, Symbol)], refused: &mut BTreeMap<Symbol, String>) {
    loop {
        let more: Vec<(Symbol, String)> = edges
            .iter()
            .filter(|(caller, callee)| refused.contains_key(callee) && !refused.contains_key(caller))
            .map(|(caller, callee)| (caller.clone(), format!("it calls `{}`: {}", callee.as_str(), refused[callee])))
            .collect();
        if more.is_empty() {
            return;
        }
        refused.extend(more);
    }
}

struct Helpers<'a> {
    methods: HashMap<Symbol, (&'a ClassId, &'a MethodDef)>,
}

impl<'a> Helpers<'a> {
    fn of(app: &'a App) -> Self {
        let mut methods = HashMap::default();
        for lc in app.library_classes.iter().filter(|lc| app.helper_modules.contains(&lc.name)) {
            for m in lc.methods() {
                if m.receiver == MethodReceiver::Instance && app.helper_method_index.get(&m.name) == Some(&lc.name) {
                    methods.insert(m.name.clone(), (&lc.name, m));
                }
            }
        }
        Helpers { methods }
    }

    // Not a class method's mark: `def self.label` may answer markup where the helper answers text.
    fn marked(&self, app: &App, name: &Symbol) -> bool {
        self.methods.get(name).is_some_and(|(owner, _)| {
            app.html_safe_method_defs.contains(&(owner.0.as_str().to_string(), name.as_str().to_string(), false))
        })
    }

    fn targets(&self, app: &App, names: &[Symbol], refused: &mut BTreeMap<Symbol, String>) -> HashMap<Symbol, (ClassId, Symbol)> {
        let mut taken: HashSet<(ClassId, String)> = app
            .views
            .iter()
            .map(|v| {
                let (dir, base) = split_view_name(v.name.as_str());
                (view_module_id(dir), base.trim_start_matches('_').to_string())
            })
            .collect();
        let mut out = HashMap::default();
        for name in names {
            let (owner, _) = self.methods[name];
            // Not `admin/icon_helper` for `Admin::IconHelper`: Python's `Views` holds a nested module by its last name.
            let dir = owner.0.as_str().split("::").map(snake_case).collect::<Vec<_>>().join("_");
            let stem = match name.as_str().strip_suffix('?') {
                Some(stem) => format!("{stem}_p"),
                None => name.as_str().replace('!', "_bang"),
            };
            let module = view_module_id(&dir);
            if !taken.insert((module.clone(), stem.clone())) {
                refused.insert(name.clone(), format!("`{}.{stem}` is already a template's", module.0.as_str()));
            }
            out.insert(name.clone(), (module, Symbol::from(format!("{dir}/{stem}"))));
        }
        out
    }
}

pub(crate) fn bare_reads(app: &App, name: &str) -> Vec<(Span, bool)> {
    let mut out = Vec::new();
    for (view, scope) in app.views.iter().zip(view_scopes(app)) {
        let unreachable = app.unreachable_views.contains(&view.name);
        calls(&view.body, &scope, &mut |e, called| {
            if called.as_str() == name {
                out.push((e.span, unreachable));
            }
        });
    }
    out
}

fn view_scopes(app: &App) -> Vec<HashSet<Symbol>> {
    let known_models: Vec<String> = app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
    let stems = PartialStems::of(&app.views);
    let elements = collection_element_locals(&app.views, app);
    let keys = render_locals_keys(&app.views, &app.controllers, &app.library_classes, &app.models);
    let template_keys = action_template_locals_keys(&app.views, &app.controllers);
    app.views
        .iter()
        .map(|view| {
            let mut scope: HashSet<Symbol> = HashSet::default();
            scope.extend(view.strict_locals.iter().flatten().map(|p| p.name.clone()));
            let (dir, base) = split_view_name(view.name.as_str());
            if !base.starts_with('_') {
                let module = if dir.is_empty() { String::new() } else { camelize_path(&snake_case(dir)) };
                let stem = if view.format.as_str() == "html" { base.to_string() } else { format!("{base}_{}", view.format.as_str()) };
                scope.extend(template_keys.get(&(module, stem)).into_iter().flatten().map(|k| Symbol::from(k.as_str())));
            }
            if base.starts_with('_') {
                scope.insert(Symbol::from(effective_record_arg(view, &elements, &known_models, &stems)));
                if let Some(key) = view_key_of(view, &stems) {
                    scope.extend(keys.get(&key).into_iter().flatten().map(|k| Symbol::from(k.as_str())));
                }
            }
            scope
        })
        .collect()
}

fn scope_of(method: &MethodDef) -> HashSet<Symbol> {
    method.params.iter().map(|p| p.name.clone()).collect()
}

fn bare_call<'e>(e: &'e Expr, scope: &HashSet<Symbol>) -> Option<&'e Symbol> {
    match &*e.node {
        ExprNode::Send { recv: None, method, args, block, parenthesized }
            if !(args.is_empty() && block.is_none() && !parenthesized && scope.contains(method)) =>
        {
            Some(method)
        }
        _ => None,
    }
}

fn calls(e: &Expr, scope: &HashSet<Symbol>, f: &mut impl FnMut(&Expr, &Symbol)) {
    if let Some(name) = bare_call(e, scope) {
        f(e, name);
    }
    e.node.for_each_child(&mut |c| calls(c, scope, f));
}

fn unsupported(app: &App, helpers: &Helpers<'_>, method: &MethodDef, target: BuildTarget) -> Option<String> {
    if method.unsupported_formals.is_some() || method.params.iter().any(|p| p.rest || p.forwarding || p.from_kwrest) {
        return Some("it takes a rest parameter".to_string());
    }
    if method.block_param.is_some() || method.has_anonymous_block {
        return Some("it takes a block".to_string());
    }
    let Some(Ty::Fn(signature)) = &method.signature else {
        return Some("its types are not known".to_string());
    };
    for (param, sig) in method.params.iter().zip(signature.params.iter()) {
        if !settled(&sig.ty) {
            return Some(format!("the type of its `{}` is not one type for every call", param.name.as_str()));
        }
        // Not a nilable one: Go's nil String is `""`, and Rust wraps the nil a call writes in a `Some`.
        if matches!(target, BuildTarget::Go | BuildTarget::Rust) && matches!(*sig.ty, Ty::Union { .. } | Ty::Nil) {
            return Some(format!("its `{}` may be nil", param.name.as_str()));
        }
    }
    if !settled(&signature.ret) {
        return Some("it does not return one type".to_string());
    }
    let mut unknown = None;
    calls(&method.body, &scope_of(method), &mut |_, name| {
        let named = name.as_str();
        if unknown.is_none()
            && !helpers.methods.contains_key(name)
            && !FRAMEWORK.contains(&named)
            && !named.ends_with("_path")
            && !named.ends_with("_url")
        {
            unknown = Some(format!("it calls `{named}`, which a helper has not been run with on this target"));
        }
    });
    if unknown.is_some() {
        return unknown;
    }
    let known: HashSet<&str> = app.models.iter().map(|m| m.name.0.as_str()).collect();
    fn walk(e: &Expr, known: &HashSet<&str>, target: BuildTarget, found: &mut Option<String>) {
        if found.is_some() {
            return;
        }
        *found = match &*e.node {
            ExprNode::Ivar { name } => Some(format!("it reads the view's `@{}`", name.as_str())),
            ExprNode::Assign { target: LValue::Ivar { name }, .. } | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => {
                Some(format!("it writes the view's `@{}`", name.as_str()))
            }
            ExprNode::Yield { .. } => Some("it yields to a block".to_string()),
            ExprNode::Super { .. } => Some("it calls `super`".to_string()),
            ExprNode::SelfRef => Some("it uses `self`, the view".to_string()),
            ExprNode::Const { path } => {
                let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                let framework = matches!(name.as_str(), "ActionView::ViewHelpers" | "ViewHelpers" | "ActiveSupport" | "Inflector" | "I18n" | "Time" | "ArgumentError" | "NoMethodError" | "RuntimeError" | "TypeError");
                (!framework && !known.contains(name.as_str())).then(|| format!("it names `{name}`, which this target's views do not have"))
            }
            ExprNode::Send { recv: None, method, block: Some(_), .. } => {
                Some(format!("it passes `{}` a block", method.as_str()))
            }
            // Not on Rust: an Array literal of Strings holds `&str`s there, and takes no `String`.
            ExprNode::Send { recv: Some(r), method, .. }
                if target == BuildTarget::Rust && matches!(method.as_str(), "<<" | "push") && matches!(r.ty, Some(Ty::Array { .. })) =>
            {
                Some("it adds to an Array".to_string())
            }
            _ => None,
        };
        e.node.for_each_child(&mut |c| walk(c, known, target, found));
    }
    let mut found = None;
    walk(&method.body, &known, target, &mut found);
    found
}

// Not left to the escape: these Strings carry no html-safe mark, so markup past a parameter or a local would be escaped again.
fn lost_marks(
    app: &App,
    helpers: &Helpers<'_>,
    e: &Expr,
    scope: &HashSet<Symbol>,
    template: bool,
    kept: bool,
    found: &mut impl FnMut(&Symbol, &str),
) {
    let marked = |name: &Symbol| helpers.marked(app, name);
    let called = bare_call(e, scope);
    if let Some(name) = called
        && kept
        && marked(name)
    {
        found(name, "its markup is kept in a local or handed on, and would be escaped there");
    }
    if let Some(name) = called
        && helpers.methods.contains_key(name)
        && let ExprNode::Send { args, .. } = &*e.node
        && args.iter().any(|a| markup(a, scope, &marked, helpers))
    {
        found(name, "a call passes it markup, which it would escape");
    }
    let keeps = match &*e.node {
        ExprNode::Assign { target: LValue::Var { .. }, .. } | ExprNode::OpAssign { target: LValue::Var { .. }, .. } => template,
        ExprNode::Send { recv: None, method, .. } => method.as_str() == "render" || helpers.methods.contains_key(method),
        ExprNode::StringInterp { .. } | ExprNode::Lambda { .. } | ExprNode::Seq { .. } => {
            e.node.for_each_child(&mut |c| lost_marks(app, helpers, c, scope, template, false, found));
            return;
        }
        _ => kept,
    };
    let keeps = keeps && !matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } if name.as_str() == "_buf");
    e.node.for_each_child(&mut |c| lost_marks(app, helpers, c, scope, template, keeps, found));
}

fn markup(e: &Expr, scope: &HashSet<Symbol>, marked: &impl Fn(&Symbol) -> bool, helpers: &Helpers<'_>) -> bool {
    let here = match &*e.node {
        ExprNode::StringInterp { .. } => return false,
        ExprNode::Send { recv: None, .. } => bare_call(e, scope).is_some_and(|name| {
            let named = name.as_str();
            named == "tag"
                || marked(name)
                || !helpers.methods.contains_key(name)
                    && !matches!(named, "pluralize" | "dom_id")
                    && !named.ends_with("_path")
                    && !named.ends_with("_url")
                    && matches!(e.ty, None | Some(Ty::Str | Ty::Untyped | Ty::Var { .. }))
        }),
        ExprNode::Send { recv: Some(r), method, .. } => {
            method.as_str() == "html_safe" || matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ViewHelpers"))
        }
        _ => false,
    };
    let mut found = here;
    e.node.for_each_child(&mut |c| found = found || markup(c, scope, marked, helpers));
    found
}

fn settled(ty: &Ty) -> bool {
    match ty {
        Ty::Union { variants } => variants.len() == 2 && variants.contains(&Ty::Nil) && variants.iter().all(settled),
        Ty::Array { elem } => settled(elem),
        Ty::Hash { key, value } => settled(key) && settled(value),
        Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Sym | Ty::Nil | Ty::Time | Ty::Class { .. } => true,
        _ => false,
    }
}

fn required_positionals(method: &mut MethodDef) {
    if let Some(Ty::Fn(signature)) = &method.signature {
        let mut params = (*signature.params).clone();
        params.iter_mut().for_each(|p| p.kind = ParamKind::Required);
        method.signature = Some(Ty::Fn(Box::new(FnTy { params: params.into(), ..(**signature).clone() })));
    }
    for param in &mut method.params {
        param.default = None;
        param.keyword = false;
        param.from_keyword = false;
    }
}

struct Qualifier<'a> {
    helpers: &'a Helpers<'a>,
    targets: &'a HashMap<Symbol, (ClassId, Symbol)>,
    spliced: &'a crate::det::HashMap<String, FormWrapperHelper>,
    refused: &'a mut BTreeMap<Symbol, String>,
}

impl Qualifier<'_> {
    fn rewrite(&mut self, e: &mut Expr, scope: &HashSet<Symbol>, jbuilder: bool) {
        e.node.for_each_child_mut(&mut |c| self.rewrite(c, scope, jbuilder));
        let Some(name) = bare_call(e, scope).cloned() else { return };
        let Some((_, method)) = self.helpers.methods.get(&name) else { return };
        if self.refused.contains_key(&name) {
            return;
        }
        let ExprNode::Send { recv, method: called, args, block, parenthesized } = &mut *e.node else { return };
        if block.is_some() {
            if !self.spliced.contains_key(name.as_str()) {
                self.refused.insert(name, "it is called with a block".to_string());
            }
            return;
        }
        if jbuilder {
            self.refused.insert(name, "a jbuilder template calls it".to_string());
            return;
        }
        match bind(method, args) {
            Ok(bound) => *args = bound,
            Err(reason) => {
                self.refused.insert(name, reason);
                return;
            }
        }
        let (module, view) = &self.targets[&name];
        *recv = Some(Expr::new(e.span, ExprNode::Const { path: module.0.as_str().split("::").map(Symbol::from).collect() }));
        *called = Symbol::from(view.as_str().rsplit('/').next().unwrap_or_default());
        *parenthesized = true;
    }
}

fn bind(method: &MethodDef, args: &[Expr]) -> Result<Vec<Expr>, String> {
    if args.iter().any(|a| {
        matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. } | ExprNode::ForwardArgs | ExprNode::ForwardKeywords | ExprNode::ForwardKeywordsWithPairs { .. })
    }) {
        return Err("a call splats its arguments".to_string());
    }
    let named = method.params.iter().any(|p| p.keyword || p.from_keyword);
    let (positional, keywords) = match args.split_last() {
        Some((last, rest)) if named && matches!(&*last.node, ExprNode::Hash { kwargs: true, .. }) => (rest, Some(last)),
        _ => (args, None),
    };
    let mut given: Vec<(Symbol, &Expr)> = Vec::new();
    if let Some(Expr { node, .. }) = keywords
        && let ExprNode::Hash { entries, .. } = &**node
    {
        for (key, value) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else {
                return Err("a call computes its keywords".to_string());
            };
            given.push((key.clone(), value));
        }
    }
    let mut rest = positional.iter();
    let mut out = Vec::new();
    let mut order = Vec::new();
    for param in &method.params {
        let name = param.name.as_str();
        let next = if param.keyword { None } else { rest.next() };
        let value = match next {
            Some(value) => value.clone(),
            None => match given.iter().position(|(key, _)| key == &param.name) {
                Some(at) => {
                    order.push(at);
                    given[at].1.clone()
                }
                None => match &param.default {
                    Some(default) if literal(default) => default.clone(),
                    Some(_) => return Err(format!("a call omits `{name}`, whose default is not a literal")),
                    None => return Err(format!("a call does not pass `{name}`")),
                },
            },
        };
        out.push(value);
    }
    if rest.next().is_some() || order.len() != given.len() {
        return Err("a call passes an argument it does not take".to_string());
    }
    // Not reordered unless pure: Ruby evaluates keywords as the call writes them.
    if !order.is_sorted() && !given.iter().all(|(_, value)| literal(value) || matches!(&*value.node, ExprNode::Var { .. } | ExprNode::Ivar { .. })) {
        return Err("a call writes its keywords in another order".to_string());
    }
    Ok(out)
}

fn literal(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(literal),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| literal(k) && literal(v)),
        _ => false,
    }
}

fn residue(app: &App, targets: &HashMap<Symbol, (ClassId, Symbol)>) -> Vec<(Symbol, String)> {
    let lowering = ViewLowerCtx::new(app);
    let mut out = Vec::new();
    for (name, (_, view)) in targets {
        let Some(view) = app.views.iter().find(|v| &v.name == view && app.helper_views.contains_key(&v.name)) else { continue };
        let mut lcs = vec![lowering.lower_untyped(view)];
        crate::lower::route_helper_receiver::qualify_lcs(&mut lcs, app);
        let mut left = None;
        for method in lcs.iter().flat_map(|lc| lc.methods()) {
            calls(&method.body, &scope_of(method), &mut |_, callee| {
                if callee.as_str() != "raise" && left.is_none() {
                    left = Some(callee.clone());
                }
            });
        }
        if let Some(callee) = left {
            out.push((name.clone(), format!("it calls `{}`, which this target's views do not have", callee.as_str())));
        }
    }
    out
}

pub(super) fn helper_class(helper: &MethodDef, module_id: ClassId, ctx: &ViewCtx) -> LibraryClass {
    fn assigned(e: &Expr, out: &mut Vec<String>) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } = &*e.node {
            out.push(name.as_str().to_string());
        }
        e.node.for_each_child(&mut |c| assigned(c, out));
    }
    let mut locals: Vec<String> = helper.params.iter().map(|p| p.name.as_str().to_string()).collect();
    assigned(&helper.body, &mut locals);
    let ctx = ctx.with_locals(locals);
    let mut method = helper.clone();
    method.body = self::walker::rewrite_helpers_in_expr(&helper.body, &ctx);
    crate::lower::controller_to_library::util::map_expr_mut(&mut method.body, &|e| match &*e.node {
        // Not unwrapped, as a template's own `raw` is where it is written out: a returned one never gets there.
        ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "raw" && args.len() == 1 => {
            Some(Expr { ty: Some(Ty::Str), ..view_helpers_call("raw", args.clone()) })
        }
        _ => None,
    });
    method.enclosing_class = Some(module_id.0.clone());
    view_module(module_id, method)
}
