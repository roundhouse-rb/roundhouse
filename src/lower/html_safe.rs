//! `<e>.html_safe` — the value-level safety mark, answered statically.
//!
//! Rails marks a String html-safe so ERB won't escape it on the way out.
//! There is no safe-string type here: `html_safe` is not a method any
//! target's String answers, and giving it one means subclassing the
//! built-in String — which the CRuby overlay does (`SafeString`) and the
//! shared runtime deliberately cannot. Under spinel the call is simply a
//! `NoMethodError`, and it took down `/u/:username`, whose page renders
//! `hat.to_html_label` — a lobsters model method whose body ends in
//! `h.html_safe`.
//!
//! Escaping in the emitted views is decided POSITIONALLY at lowering
//! time (the view walker wraps `<%= expr %>` in `html_escape`), so what
//! the mark actually carries is one fact: *do not escape the result of
//! this method*. That fact belongs in the IR rather than in a runtime
//! type, so this pass records it and erases the call:
//!
//! * every method whose body can return `<e>.html_safe` is recorded in
//!   `App::html_safe_methods`, which the view walker consults before it
//!   wraps a call in `html_escape`;
//! * `<e>.html_safe` itself becomes `<e>`.
//!
//! Marking the whole METHOD when only one branch carries the mark is a
//! deliberate simplification. Lobsters' `Comment#score_display` returns
//! a score, `"~"`, or `"&nbsp;".html_safe`; the two unmarked branches
//! are a number and a tilde, so not escaping them renders identically.
//! A method mixing marked markup with genuinely escapable user text
//! is read branch by branch (`lower::markup_text`): a view helper's text
//! is escaped where it returns, and a model's method gets a copy that
//! does so for the view to call.
//!
//! Views and CONTROLLERS are deliberately left alone, for the same
//! reason in two places: a mark written at a call site is answered by
//! whoever lowers that call site, and erasing it first turns the answer
//! into its opposite. `<%= x.html_safe %>` belongs to the view walker.
//! `render html: content.html_safe` belongs to
//! `controller_to_library::rewrites`, which peels the mark to decide
//! whether the body needs `html_escape` — running ahead of it made `/u`
//! serve its whole cached page as escaped text (`&lt;div class=…`),
//! which is how this boundary was found.
//!
//! A controller `.html_safe` that is NOT a `render html:` argument
//! therefore still reaches the target and still raises there. None
//! exists in the corpus, and the fix when one shows up is to teach the
//! consuming lowering, not to widen the erasure.
//!
//! ## The Action Text filter-chain exemption
//!
//! The same fact arrives from one more place, without anyone writing
//! `.html_safe`: campfire's `ActionText::Content::Filter.apply` wraps
//! every filter's product back into `ActionText::Content.new(...)`, and
//! an `ActionText::Content`'s `to_s` is born html-safe in Rails — which
//! is the only reason `MessagesHelper#message_presentation`'s
//!
//! ```text
//! auto_link h(ContentFilters::TextMessagePresentationFilters.apply(...))
//! ```
//!
//! renders markup instead of escaped text. Neither lane here carries
//! that mark at runtime (the shared runtime has no safe-buffer type by
//! design, and the overlay's gem sanitizer answers a plain String), so
//! `h` escaped the sanitized body and every HTML message rendered as
//! its own source — found in a browser the day the safe-list sanitizer
//! stopped raising.
//!
//! The type is not recoverable by inference — the chain runs through a
//! `*splat` of class objects and a `reduce`, so `Filters#apply` types
//! `untyped` — but the CONSTRUCTION is statically visible: a constant
//! initialized `ActionText::Content::Filters.new(...)` is a filter
//! chain, and `h(<that constant>.apply(...))` is Rails-defined to pass
//! the markup through. So this pass collects those constants and
//! rewrites the call to `<chain>.apply(...).to_s` — same escape
//! exemption, decided at the call-site rewrite layer where every other
//! exemption in this runtime is decided.

use crate::app::App;
use crate::dialect::ModelBodyItem;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

pub fn apply_html_safe_lowering(app: &mut App) {
    apply_filter_chain_h_exemption(app);
    let components_of = components(app);
    let read = |app: &App, lc: &crate::dialect::LibraryClass, m: &crate::dialect::MethodDef| {
        !components_of.contains(lc.name.0.as_str())
            && !app.helper_modules.contains(&lc.name)
            && !from_source_gem(&app.sources, m)
            && !from_view_helper(&app.sources, m)
    };
    let answers: crate::det::HashMap<(String, String, bool), bool> =
        super::markup_text::apply_outside_helpers(app, &read).into_iter().collect();
    // Collect before rewriting: the marks are what is about to be erased.
    let mut safe: Vec<(String, Symbol, bool)> = Vec::new();
    let mut whole: Vec<(String, Symbol, bool)> = Vec::new();
    let singleton = |m: &crate::dialect::MethodDef| m.receiver == crate::dialect::MethodReceiver::Class;
    let (instance, class) = readers(app);
    for model in &app.models {
        for item in &model.body {
            if let ModelBodyItem::Method { method, .. } = item {
                let own = if singleton(method) { &class } else { &instance };
                let key = (model.name.0.as_str().to_string(), method.name.as_str().to_string(), singleton(method));
                if answers.get(&key).copied().unwrap_or_else(|| returns_html_safe(&method.body, own)) {
                    safe.push((model.name.0.as_str().to_string(), method.name.clone(), singleton(method)));
                }
                if wholly_html_safe(&method.body) {
                    whole.push((model.name.0.as_str().to_string(), method.name.clone(), singleton(method)));
                }
            }
        }
    }
    for lc in &app.library_classes {
        for m in lc.methods() {
            let own = if singleton(m) { &class } else { &instance };
            let key = (lc.name.0.as_str().to_string(), m.name.as_str().to_string(), singleton(m));
            if answers.get(&key).copied().unwrap_or_else(|| returns_html_safe(&m.body, own)) {
                safe.push((lc.name.0.as_str().to_string(), m.name.clone(), singleton(m)));
            }
            if wholly_html_safe(&m.body) {
                whole.push((lc.name.0.as_str().to_string(), m.name.clone(), singleton(m)));
            }
        }
    }
    drop((instance, class));
    for (owner, name, singleton) in whole {
        app.html_safe_whole_defs.insert((owner, name.as_str().to_string(), singleton));
    }
    for (owner, name, singleton) in safe {
        app.html_safe_method_defs.insert((owner.clone(), name.as_str().to_string(), singleton));
        app.html_safe_method_owners.insert((owner, name.as_str().to_string()));
        app.html_safe_methods.insert(name);
    }
    for model in &mut app.models {
        for item in &mut model.body {
            match item {
                ModelBodyItem::Method { method, .. } => rewrite(&mut method.body),
                ModelBodyItem::Scope { scope, .. } => rewrite(&mut scope.body),
                ModelBodyItem::Unknown { expr, .. } => rewrite(expr),
                _ => {}
            }
        }
    }
    if !app.native_object_extend {
        super::markup_text::apply(app);
    }
    let components = components(app);
    // CRuby and JRuby (`app.native_object_extend`) ship `SafeString`
    // (`String#html_safe` / `html_safe?` + SafeString-aware `html_escape`),
    // so view helpers (`app/helpers/*.rb`) keep their runtime `.html_safe`
    // marks across value boundaries the static view walker cannot see
    // (e.g. wrapper blocks like `Timing.span { helper }` or helpers
    // inspecting `html.html_safe?`), matching ViewComponents and source gems.
    // Model methods and strict targets still erase the mark statically.
    let preserve_helpers = app.native_object_extend;
    for lc in &mut app.library_classes {
        if components.contains(lc.name.0.as_str()) {
            continue;
        }
        for m in lc.methods_mut().filter(|m| {
            !from_source_gem(&app.sources, m) && !(preserve_helpers && from_view_helper(&app.sources, m))
        }) {
            rewrite(&mut m.body);
            m.params.iter_mut().filter_map(|p| p.default.as_mut()).for_each(rewrite);
        }
    }
    // A TEST's mark builds an argument (campfire's
    // `view.send(:auto_link_text, "<pre>…".html_safe)`): on CRuby/JRuby
    // (`preserve_helpers`), `SafeString` is live so tests keep `.html_safe`;
    // strict targets erase it as a model's.
    if !preserve_helpers {
        for tm in &mut app.test_modules {
            if let Some(setup) = &mut tm.setup {
                rewrite(setup);
            }
            for t in &mut tm.tests {
                rewrite(&mut t.body);
            }
            for m in &mut tm.helpers {
                rewrite(&mut m.body);
            }
        }
    }
}

// Nor a component's (a class whose instances answer `render_in`, a ViewComponent): it renders on the view context too,
// and its marks reach the page through the gem's code (a slot's `to_s`), past any lowering that reads the mark.
fn components(app: &App) -> crate::det::HashSet<String> {
    app.library_classes
        .iter()
        .filter(|lc| crate::lower::renderable::renders_itself(app, &lc.name))
        .map(|lc| lc.name.0.as_str().to_string())
        .collect()
}

// A source gem's method runs on the view context at request time (simple_form's `content = "".html_safe`, then
// `content.safe_concat …`): the Ruby family's `SafeString` answers the mark there, which erasing would drop.
fn from_source_gem(sources: &[crate::span::SourceFile], m: &crate::dialect::MethodDef) -> bool {
    (m.name_span.file.0 as usize)
        .checked_sub(1)
        .and_then(|i| sources.get(i))
        .is_some_and(|f| crate::ingest::absence_guards::is_source_gem_path(&f.path))
}

pub(super) fn from_view_helper(sources: &[crate::span::SourceFile], m: &crate::dialect::MethodDef) -> bool {
    (m.name_span.file.0 as usize)
        .checked_sub(1)
        .and_then(|i| sources.get(i))
        .is_some_and(|f| f.path.starts_with("app/helpers/") || f.path.contains("/app/helpers/"))
}

fn expr_calls_method(e: &Expr, target: &str) -> bool {
    let mut found = matches!(
        &*e.node,
        ExprNode::Send { method, .. } if method.as_str() == target
    );
    if !found {
        e.node.for_each_child(&mut |c| found |= expr_calls_method(c, target));
    }
    found
}

fn expr_has_forwarded_render(e: &Expr) -> bool {
    let is_forwarded = matches!(
        &*e.node,
        ExprNode::Send { method, .. } if method.as_str() == "render_keyword_options"
    ) || matches!(
        &*e.node,
        ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "render"
                && args.iter().any(|a| {
                    a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0
                        || matches!(
                            &*a.node,
                            ExprNode::KeywordSplat { .. }
                                | ExprNode::ForwardKeywords
                                | ExprNode::ForwardKeywordsWithPairs { .. }
                        )
                })
    );
    if is_forwarded {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= expr_has_forwarded_render(c));
    found
}

fn app_has_forwarded_render(app: &App) -> bool {
    app.library_classes
        .iter()
        .any(|lc| lc.methods().any(|m| expr_has_forwarded_render(&m.body)))
        || app
            .controllers
            .iter()
            .any(|c| c.actions().any(|a| expr_has_forwarded_render(&a.body)))
}

fn app_calls_html_safe(app: &App) -> bool {
    app.library_classes
        .iter()
        .any(|lc| lc.methods().any(|m| expr_calls_method(&m.body, "html_safe")))
        || app
            .controllers
            .iter()
            .any(|c| c.actions().any(|a| expr_calls_method(&a.body, "html_safe")))
}

/// Every other target has no safe String (Spinel has one where components render
/// or where forwarded `render(**options)` receives `.html_safe` markup): a
/// source gem's marks are erased there, as the app's are.
/// Not erased on Spinel when `spinel_keeps_marks` holds: its tree ships a safe
/// String then (`runtime/spinel/safe_string_spinel.rb`), which
/// `project::inject_spinel_active_support_requires` loads on this same test.
pub fn spinel_keeps_marks(app: &App) -> bool {
    app.library_classes.iter().any(|lc| lc.name.0.as_str() == "ViewComponent::Base")
        || (app_has_forwarded_render(app) && app_calls_html_safe(app))
}

/// The methods whose marks `lower_for_target` would erase, as `(class, class method?, name)`: where Spinel keeps the
/// marks, what they return can be a `SafeString` the analyzer types as String.
pub fn spinel_marked_methods(app: &App) -> crate::det::HashSet<(String, bool, String)> {
    let components = components(app);
    let render_kw = app_has_forwarded_render(app);
    app.library_classes
        .iter()
        .flat_map(|lc| {
            let keep_all = components.contains(lc.name.0.as_str());
            lc.methods()
                .filter(move |m| {
                    keep_all
                        || from_source_gem(&app.sources, m)
                        || (render_kw && expr_calls_method(&m.body, "html_safe"))
                })
                .map(move |m| {
                    let class_method = matches!(m.receiver, crate::dialect::MethodReceiver::Class);
                    (lc.name.0.as_str().to_string(), class_method, m.name.as_str().to_string())
                })
        })
        .collect()
}

pub fn lower_for_target(app: &App, target: crate::build_target::BuildTarget) -> Option<App> {
    use crate::build_target::BuildTarget;
    if matches!(target, BuildTarget::Ruby | BuildTarget::Jruby) {
        return None;
    }
    if target == BuildTarget::Spinel && spinel_keeps_marks(app) {
        return None;
    }
    fn marks(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv: Some(_), method, args, block: None, .. } if method.as_str() == "html_safe" && args.is_empty());
        e.node.for_each_child(&mut |c| found |= marks(c));
        found
    }
    let components = components(app);
    let kept = |lc: &crate::dialect::LibraryClass, m: &crate::dialect::MethodDef, sources: &[crate::span::SourceFile]| {
        from_source_gem(sources, m) || components.contains(lc.name.0.as_str())
    };
    if !app.library_classes.iter().any(|lc| lc.methods().any(|m| kept(lc, m, &app.sources) && marks(&m.body))) {
        return None;
    }
    let mut app = app.clone();
    let sources = std::mem::take(&mut app.sources);
    for lc in app.library_classes.iter_mut() {
        let keep_all = components.contains(lc.name.0.as_str());
        for m in lc.methods_mut().filter(|m| keep_all || from_source_gem(&sources, m)) {
            rewrite(&mut m.body);
        }
    }
    app.sources = sources;
    Some(app)
}

/// Helpers that build markup and escape what they are handed, so Rails answers their result html-safe. Deliberately
/// not `raw`, which marks its argument safe unescaped (that stays an explicit `.html_safe`'s decision), nor `sanitize`,
/// `highlight`, `simple_format`, `escape_once` or `safe_join`: Rails answers those html-safe too, but the runtime
/// here has no sanitizer, no `highlight` or `escape_once`, a `simple_format` that writes its text as given
/// (`ViewHelpers.simple_format`, the `sanitize: false` form), and a `safe_join` that only joins (Ruby lowers the
/// view context to `ViewHelpers`), so an inferred mark would leave caller text unescaped with nothing behind the
/// claim. Nor `label_tag` or `submit_tag`: `ViewHelpers` has no such method, only the Ruby emitter's lowering of a
/// view context call reaches them, so Spinel can't compile a call to either. Nor `button_to`: the runtime writes its `method:` value into a hidden input's attribute unescaped. Add one
/// here together with the runtime that makes it true.
const SAFE_BUFFER_HELPERS: &[&str] = &[
    "link_to", "link_to_if", "mail_to", "image_tag", "favicon_link_tag", "content_tag", "javascript_include_tag", "javascript_tag",
    "stylesheet_link_tag",
];

/// Every definition, across the app's classes, of each method by name, so a presenter's `h` can be read through.
/// Instance and class methods are kept apart: a bare `h` in a `def self.x` is the class-level `h`. Every definition is
/// kept, not the enclosing class's: a subclass that overrides `h` answers the inherited method's `h.link_to` with its
/// own, so a name counts only if each definition of it does. A definition counts if a `sig/` declares it to return
/// `ActionView::Base` (the app's, or one a gem compiled from source ships: what a memoized reader, which can hold
/// anything, needs, as the memo is not read) and no return of its body is known to be anything else, or if its body
/// proves it. A definition that takes parameters is kept too,
/// flagged: `def h(_x = nil)` is answered by a call with none, and what it returns isn't read, so unless it is declared
/// it fails the name.
/// The proof of a name is cached by `(name, depth)`: a chain of readers each with many definitions would otherwise be
/// re-scanned once per caller and per level.
#[derive(Default)]
struct OwnMethods<'a> {
    defs: crate::det::HashMap<&'a str, Vec<Def<'a>>>,
    proved: std::cell::RefCell<crate::det::HashMap<(String, usize), bool>>,
    /// The app defines `ActionController::Base.helpers` or `ActiveDecorator::ViewContext.current` itself: the path
    /// then names the app's method, not the framework's, and the matching form is not a view context.
    helpers_shadowed: bool,
    current_shadowed: bool,
}

/// One definition of a method name: its body, whether it takes no parameters, and whether a `sig/` declares it
/// `-> ActionView::Base`.
struct Def<'a> {
    body: &'a Expr,
    bare: bool,
    declared: bool,
}

fn readers(app: &App) -> (OwnMethods<'_>, OwnMethods<'_>) {
    let methods = app
        .models
        .iter()
        .flat_map(|model| {
            model.body.iter().filter_map(move |i| match i {
                ModelBodyItem::Method { method, .. } => Some((&model.name, method)),
                _ => None,
            })
        })
        .chain(app.library_classes.iter().flat_map(|lc| lc.methods().map(move |m| (&lc.name, m))));
    let (mut instance, mut class) = (OwnMethods::default(), OwnMethods::default());
    for (owner, m) in methods {
        let singleton = m.receiver == crate::dialect::MethodReceiver::Class;
        let into = if singleton { &mut class } else { &mut instance };
        // The sidecar keys a class's methods by name alone: an instance method trusts a declaration only if it was
        // declared as an instance method (`declares_view_context`), and a class-side one trusts none.
        let declared = !singleton && declares_view_context(app, owner, m);
        into.defs.entry(m.name.as_str()).or_default().push(Def { body: &m.body, bare: m.params.is_empty(), declared });
    }
    // `extend M` (on the class or on a subclass) answers a class-level `h` from `M`'s INSTANCE methods, ahead of an
    // inherited `def self.h`. The IR doesn't say which module is extended where, so every module's instance method is
    // also a definition of that name at class level: a name counts only if each of them does too. Unrelated names keep
    // their two maps apart.
    for lc in app.library_classes.iter().filter(|lc| lc.is_module) {
        for m in lc.methods().filter(|m| m.receiver != crate::dialect::MethodReceiver::Class) {
            class.defs.entry(m.name.as_str()).or_default().push(Def { body: &m.body, bare: m.params.is_empty(), declared: false });
        }
    }
    let defines = |owner: &str, name: &str| {
        app.library_classes.iter().any(|lc| {
            lc.name.0.as_str() == owner
                && lc.methods().any(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == name)
        })
    };
    let (helpers, current) = (defines("ActionController::Base", "helpers"), defines("ActiveDecorator::ViewContext", "current"));
    for o in [&mut instance, &mut class] {
        o.helpers_shadowed = helpers;
        o.current_shadowed = current;
    }
    (instance, class)
}

/// Does EVERY return of `body` satisfy `leaf`: each branch's tail, and each explicit `return`? One that doesn't
/// (an early `return Linker.new if x`, a branch of caller text) fails the whole body.
fn every_return(body: &Expr, leaf: &dyn Fn(&Expr) -> bool) -> bool {
    fn tail(e: &Expr, leaf: &dyn Fn(&Expr) -> bool) -> bool {
        match &*e.node {
            ExprNode::Seq { exprs } => exprs.last().is_some_and(|l| tail(l, leaf)),
            ExprNode::Let { body, .. } => tail(body, leaf),
            ExprNode::If { then_branch, else_branch, .. } => tail(then_branch, leaf) && tail(else_branch, leaf),
            ExprNode::Case { arms, .. } => !arms.is_empty() && arms.iter().all(|a| tail(&a.body, leaf)),
            ExprNode::Return { value } => tail(value, leaf),
            _ => leaf(e),
        }
    }
    fn returns(e: &Expr, leaf: &dyn Fn(&Expr) -> bool) -> bool {
        let mut ok = match &*e.node {
            ExprNode::Return { value } => tail(value, leaf),
            _ => true,
        };
        e.node.for_each_child(&mut |c| ok &= returns(c, leaf));
        ok
    }
    tail(body, leaf) && returns(body, leaf)
}

fn const_is(e: &Expr, want: &[&str]) -> bool {
    // A rooted `::Foo::Bar` arrives with an empty leading segment; `::Baz::Foo::Bar` still doesn't match.
    matches!(&*e.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).skip_while(|p| p.is_empty()).eq(want.iter().copied()))
}

/// Is this expression positively the view context? Only the framework's own forms count, by their full constant
/// path: `ActionController::Base.helpers` and `ActiveDecorator::ViewContext.current`; either side of an `||` of
/// those; or a bare call to a zero-argument method of the same class (a presenter's `h`) every return of which is
/// one, or that a `sig/` declares `-> ActionView::Base` (`declares_view_context`): a memoized reader (`@v ||= …`) can
/// hold whatever anything in the program sets, so its body proves nothing and the declaration is the author's word for
/// it, unless a return of the body is known to be something else (`known_other`). A reader reached through `alias_method` is declared under its own name. A method named `helpers` or `view_context` is not special: if the class defines it, it is read like any
/// other, and if it doesn't, nothing here says what it answers. Anything else, an untyped receiver included, is
/// not: a mark taken on a guess is a mark on text a user wrote.
fn is_view_context(e: &Expr, own: &OwnMethods, depth: usize) -> bool {
    match &*e.node {
        ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } => {
            is_view_context(left, own, depth) && is_view_context(right, own, depth)
        }
        ExprNode::Send { recv, method, args, block: None, .. } if args.is_empty() => match (recv, method.as_str()) {
            (Some(r), "helpers") if const_is(r, &["ActionController", "Base"]) => !own.helpers_shadowed,
            (Some(r), "current") if const_is(r, &["ActiveDecorator", "ViewContext"]) => !own.current_shadowed,
            (None, name) => reads_view_context(name, own, depth),
            (Some(r), name) if matches!(&*r.node, ExprNode::SelfRef) => reads_view_context(name, own, depth),
            _ => false,
        },
        _ => false,
    }
}

/// The calls `wanted` names whose receiver is positively the view context (`h.link_to`).
pub(crate) fn calls_on_view(app: &App, wanted: &dyn Fn(&str) -> bool) -> crate::det::HashSet<crate::span::Span> {
    fn walk(e: &Expr, wanted: &dyn Fn(&str) -> bool, on_view: &dyn Fn(&Expr) -> bool, out: &mut crate::det::HashSet<crate::span::Span>) {
        if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node
            && wanted(method.as_str())
            && on_view(r)
        {
            out.insert(e.span);
        }
        e.node.for_each_child(&mut |c| walk(c, wanted, on_view, out));
    }
    let mut any = false;
    super::for_each_emit_body_ref(app, &mut |body| {
        any = any || {
            let mut found = Default::default();
            walk(body, wanted, &|_| true, &mut found);
            !found.is_empty()
        }
    });
    let mut out = Default::default();
    // Not the readers of every class for an app with no such call.
    if !any {
        return out;
    }
    let (instance, class) = readers(app);
    let models = app.models.iter().flat_map(|model| model.methods());
    for m in models.chain(app.library_classes.iter().flat_map(|lc| lc.methods())) {
        let own = if m.receiver == crate::dialect::MethodReceiver::Class { &class } else { &instance };
        walk(&m.body, wanted, &|r| is_view_context(r, own, 0), &mut out);
    }
    out
}

/// Does a `sig/` declare this instance method `-> ActionView::Base`, the view context? Only an instance declaration
/// counts: the signature table keys a class's methods by name alone, so `def self.h` would otherwise vouch for `def h`
/// (`App::rbs_instance_methods` says which side it was).
/// A sidecar is the one place an
/// author can say what a reader answers that its body cannot show, such as a memo (`@v ||= …`), which anything in the
/// program may set. The app's own and a source gem's are merged into one table (`ingest::app::read_source_gem_sigs`),
/// the app's winning. It is the author's claim, as an explicit `.html_safe` is, so a gem's is taken only for a
/// definition its own files hold: not for an app's or another gem's, nor for the app's own `h` in a gem class it reopens.
fn declares_view_context(app: &App, owner: &crate::ident::ClassId, method: &crate::dialect::MethodDef) -> bool {
    use crate::ty::Ty;
    let name = &method.name;
    let Some(declared_by) = app.rbs_instance_methods.get(owner).and_then(|names| names.get(name)) else {
        return false;
    };
    if let Some(gem) = declared_by {
        let written_by = app.source_path(method.name_span.file).and_then(crate::ingest::absence_guards::source_gem_name);
        if written_by.as_ref() != Some(gem) {
            return false;
        }
    }
    let Some(Ty::Fn(f)) = app.rbs_signatures.get(owner).and_then(|methods| methods.get(name)) else {
        return false;
    };
    matches!(&*f.ret, Ty::Class { id, .. } if id.0.as_str() == "ActionView::Base") && names_the_frameworks_view(app, owner, name)
}

/// Does the `ActionView::Base` in this method's declaration name the framework's? The signature holds the name as
/// written, and inside `module Vendor` a relative one is `Vendor::ActionView::Base` where the program has a
/// `Vendor::ActionView`. `::ActionView::Base` always is the framework's. Where the declaration's nesting isn't the
/// owner's own path (`class Vendor::Presenter`, `class ::Presenter`), any nested `ActionView` might be the one meant.
fn names_the_frameworks_view(app: &App, owner: &crate::ident::ClassId, name: &Symbol) -> bool {
    let spelled = app.rbs_spellings.get(owner).and_then(|methods| methods.get(name)).and_then(|s| s.get("ActionView::Base"));
    if spelled.is_some_and(|(written, _)| written == "::ActionView::Base") {
        return true;
    }
    let nesting_known = spelled.is_some_and(|(_, nesting_matches)| *nesting_matches);
    let shadows = |class: &crate::ident::ClassId| {
        let class = class.0.as_str();
        class.match_indices("::ActionView").any(|(at, found)| {
            let (scope, rest) = (&class[..at], &class[at + found.len()..]);
            let within = owner.0.as_str().strip_prefix(scope).is_some_and(|r| r.is_empty() || r.starts_with("::"));
            (rest.is_empty() || rest.starts_with("::")) && (within || !nesting_known)
        })
    };
    !(app.library_classes.iter().any(|c| shadows(&c.name))
        || app.models.iter().any(|m| shadows(&m.name))
        || app.controllers.iter().any(|c| shadows(&c.name))
        || app.rbs_signatures.keys().any(shadows))
}

/// Is this a type the analyzer knows, and not the view context? A memo's body answers `untyped`, which is no word
/// either way; a body that answers an app object says what it is, and a declaration doesn't outrank it (a typable
/// body wins at dispatch, whichever source declared the method). `nil` is no view context but is no value to call
/// a helper on either.
fn known_other(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    match ty {
        Ty::Untyped | Ty::Var { .. } | Ty::Nil => false,
        Ty::Class { id, .. } => id.0.as_str() != "ActionView::Base",
        Ty::Union { variants } => variants.iter().any(known_other),
        _ => true,
    }
}

fn reads_view_context(name: &str, own: &OwnMethods, depth: usize) -> bool {
    if depth >= 3 {
        return false;
    }
    let key = (name.to_string(), depth);
    if let Some(&known) = own.proved.borrow().get(&key) {
        return known;
    }
    let proved = own
        .defs
        .get(name)
        .is_some_and(|defs| {
            defs.iter().all(|d| {
                (d.declared && every_return(d.body, &|l| !l.ty.as_ref().is_some_and(known_other)))
                    || (d.bare && every_return(d.body, &|l| is_view_context(l, own, depth + 1)))
            })
        });
    own.proved.borrow_mut().insert(key, proved);
    proved
}

fn is_view_helper_call(e: &Expr, own: &OwnMethods) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(r), method, block: None, .. }
        if SAFE_BUFFER_HELPERS.contains(&method.as_str()) && is_view_context(r, own, 0))
}

/// Does EVERY return of this body come from a view-context helper? A mark is per method, so one branch that returns
/// caller text would be written unescaped with the rest: unlike an explicit `.html_safe`, which the author wrote,
/// this mark is inferred and has to hold for each branch.
fn wholly_view_helper(body: &Expr, own: &OwnMethods) -> bool {
    every_return(body, &|l| is_view_helper_call(l, own))
}

/// Can this body return a marked value? Every tail position is a
/// candidate — `if`/`case` branches included, since any of them can be
/// the value the caller sees.
fn returns_html_safe(body: &Expr, own: &OwnMethods) -> bool {
    fn marked(body: &Expr) -> bool {
        match &*body.node {
            ExprNode::Send { method, args, block: None, recv: Some(_), .. } => {
                method.as_str() == "html_safe" && args.is_empty()
            }
            ExprNode::Seq { exprs } => exprs.last().map(marked).unwrap_or(false),
            ExprNode::Let { body, .. } => marked(body),
            ExprNode::If { then_branch, else_branch, .. } => marked(then_branch) || marked(else_branch),
            ExprNode::Case { arms, .. } => arms.iter().any(|a| marked(&a.body)),
            _ => false,
        }
    }
    marked(body) || wholly_view_helper(body, own)
}

/// Every return marked, each branch's tail and each explicit `return` (unlike `returns_html_safe`, where one is enough).
fn wholly_html_safe(body: &Expr) -> bool {
    fn tail(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Send { method, args, block: None, recv: Some(_), .. } => method.as_str() == "html_safe" && args.is_empty(),
            ExprNode::Seq { exprs } => exprs.last().is_some_and(tail),
            ExprNode::Let { body, .. } => tail(body),
            ExprNode::If { then_branch, else_branch, .. } => tail(then_branch) && tail(else_branch),
            ExprNode::Return { value } => tail(value),
            _ => false,
        }
    }
    fn returns(e: &Expr) -> bool {
        let mut ok = match &*e.node {
            ExprNode::Return { value } => tail(value),
            _ => true,
        };
        e.node.for_each_child(&mut |c| ok &= returns(c));
        ok
    }
    tail(body) && returns(body)
}

fn rewrite(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut rewrite);
    let ExprNode::Send { recv: Some(_), method, args, block: None, .. } = &*expr.node else {
        return;
    };
    if method.as_str() != "html_safe" || !args.is_empty() {
        return;
    }
    let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
    let ExprNode::Send { recv, .. } = node else { unreachable!() };
    let inner = recv.unwrap();
    // Keep the outer node's own type where the mark carried one: the
    // receiver is a String either way, and a `None` ty here would make
    // the type-gated passes downstream give up on a value they could
    // read before.
    let ty = expr.ty.clone().or_else(|| inner.ty.clone());
    if inner.hint().is_some() {
        expr.set_hint(*inner.hint());
    }
    *expr.node = *inner.node;
    expr.ty = ty;
}

/// See "The Action Text filter-chain exemption" in the module note:
/// `h(<chain>.apply(x))` / `html_escape(<chain>.apply(x))` becomes
/// `<chain>.apply(x).to_s` for every constant the app initialized as
/// `ActionText::Content::Filters.new(...)`.
fn apply_filter_chain_h_exemption(app: &mut App) {
    // The chains, as owner-qualified constant paths — campfire's
    // `module ContentFilters; TextMessagePresentationFilters = ...`
    // yields ["ContentFilters", "TextMessagePresentationFilters"].
    let mut chains: Vec<Vec<Symbol>> = Vec::new();
    let mut collect = |owner: &crate::ident::ClassId, constants: Vec<&(Symbol, Expr)>| {
        for (name, init) in constants {
            let ExprNode::Send { method, recv: Some(recv), block: None, .. } = &*init.node else {
                continue;
            };
            if method.as_str() != "new" {
                continue;
            }
            let ExprNode::Const { path } = &*recv.node else { continue };
            if !path_is(path, &["ActionText", "Content", "Filters"]) {
                continue;
            }
            let mut qualified: Vec<Symbol> =
                owner.0.as_str().split("::").map(Symbol::from).collect();
            qualified.push(name.clone());
            chains.push(qualified);
        }
    };
    for lc in &app.library_classes {
        collect(&lc.name, lc.constants().collect());
    }
    if chains.is_empty() {
        return;
    }
    for model in &mut app.models {
        for item in &mut model.body {
            match item {
                ModelBodyItem::Method { method, .. } => unescape_chain_h(&mut method.body, &chains),
                ModelBodyItem::Scope { scope, .. } => unescape_chain_h(&mut scope.body, &chains),
                ModelBodyItem::Unknown { expr, .. } => unescape_chain_h(expr, &chains),
                _ => {}
            }
        }
    }
    for lc in &mut app.library_classes {
        for m in lc.methods_mut() {
            unescape_chain_h(&mut m.body, &chains);
        }
    }
}

fn path_is(path: &[Symbol], want: &[&str]) -> bool {
    path.len() == want.len() && path.iter().zip(want).all(|(s, w)| s.as_str() == *w)
}

/// Does the constant path written at a call site name one of the
/// chains? Exact match, or the written path is a trailing segment of
/// the qualified one — how a reference inside the owning module spells
/// it (`TextMessagePresentationFilters` from inside `ContentFilters`).
fn names_chain(written: &[Symbol], chains: &[Vec<Symbol>]) -> bool {
    chains.iter().any(|q| {
        written.len() <= q.len()
            && q[q.len() - written.len()..]
                .iter()
                .zip(written)
                .all(|(a, b)| a.as_str() == b.as_str())
    })
}

fn unescape_chain_h(expr: &mut Expr, chains: &[Vec<Symbol>]) {
    expr.node.for_each_child_mut(&mut |e| unescape_chain_h(e, chains));
    {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else {
            return;
        };
        let name = method.as_str();
        if name != "h" && name != "html_escape" {
            return;
        }
        if args.len() != 1 {
            return;
        }
        // Bare `h(...)`, or spelled through the helper module.
        if let Some(r) = recv {
            let ExprNode::Const { path } = &*r.node else { return };
            if path.last().map(|s| s.as_str()) != Some("ViewHelpers") {
                return;
            }
        }
        let ExprNode::Send { method: inner_m, recv: Some(inner_r), block: None, .. } =
            &*args[0].node
        else {
            return;
        };
        if inner_m.as_str() != "apply" {
            return;
        }
        let ExprNode::Const { path } = &*inner_r.node else { return };
        if !names_chain(path, chains) {
            return;
        }
    }
    let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
    let ExprNode::Send { args, .. } = node else { unreachable!() };
    let inner = args.into_iter().next().unwrap();
    let span = expr.span;
    *expr = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(inner),
            method: Symbol::from("to_s"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
}
