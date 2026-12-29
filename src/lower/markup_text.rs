//! Rails' html-safe mark, worked out at compile time for a target whose Strings carry none (Spinel, the strict ones).
//!
//! `lower::html_safe` erases `.html_safe`, and a view then needs to know which app helper answers markup and which
//! hands back text. This pass reads each helper body the way `SafeBuffer` would behave at run time:
//!
//! * text put into marked markup (`link_to(…) + text`, `out << text`, `safe_join([…, text])`, a captured block's
//!   value) is escaped where it goes in;
//! * a helper with a marked return escapes its other returns, so it answers markup from every one, and is recorded as
//!   one that does;
//! * any other helper answers text, which the view escapes.
//!
//! What it cannot read counts as text. A page then shows a tag's source where Rails shows the tag, which is seen;
//! the other way round, what a user typed becomes the page's own markup.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{BoolOpKind, Expr, ExprNode, LValue, Literal, OpAssignOp};
use crate::ident::{ClassId, Symbol};
use crate::lower::view_to_library::HtmlSafeMarks;
use crate::ty::Ty;

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    /// nil or `""`: either reading is right.
    Empty,
    Markup,
    Text,
    /// These positional parameters as given, or text: markup exactly where each argument is.
    Given(Vec<usize>),
    /// Markup on one path and text on another.
    Mixed,
}

impl Kind {
    fn join(self, other: Kind) -> Kind {
        match (self, other) {
            (Kind::Empty, k) | (k, Kind::Empty) => k,
            (Kind::Markup, Kind::Markup) => Kind::Markup,
            (Kind::Markup | Kind::Mixed, _) | (_, Kind::Markup | Kind::Mixed) => Kind::Mixed,
            (Kind::Given(mut a), Kind::Given(b)) => {
                a.extend(b);
                a.sort_unstable();
                a.dedup();
                Kind::Given(a)
            }
            (Kind::Given(a), Kind::Text) | (Kind::Text, Kind::Given(a)) => Kind::Given(a),
            (Kind::Text, Kind::Text) => Kind::Text,
        }
    }
}

type Key = (ClassId, Symbol);

/// Whose method a body is, which decides what a bare call can reach.
#[derive(Clone, Copy)]
enum Host<'a> {
    Helper,
    /// A model, where a bare `label` or `tag` is a column or an association before it is a helper's name.
    Model(&'a HtmlSafeMarks, bool),
    /// Any other class: Action View's helper of a name no definition of the app's comes before, on an instance or the class itself.
    Class(&'a HtmlSafeMarks, bool),
}

/// A method outside the helpers whose body marks a String.
#[derive(Clone, Copy, PartialEq)]
enum Site {
    Model(usize, usize),
    Class(usize, usize),
}

impl Site {
    fn method<'a>(self, app: &'a App, marks: &'a HtmlSafeMarks) -> (&'a ClassId, &'a MethodDef, Host<'a>) {
        match self {
            Site::Model(m, i) => match &app.models[m].body[i] {
                ModelBodyItem::Method { method, .. } => (&app.models[m].name, method, Host::Model(marks, method.receiver == MethodReceiver::Class)),
                _ => unreachable!("a site is a method"),
            },
            Site::Class(c, i) => {
                let method = app.library_classes[c].method_at(i);
                (&app.library_classes[c].name, method, Host::Class(marks, method.receiver == MethodReceiver::Class))
            }
        }
    }
}

/// The name of the copy of `name` a view calls, whose text returns are escaped.
pub(crate) fn twin_name(name: &str) -> String {
    format!("rh_markup_{name}")
}

/// Whether `class` is itself one of those under `key`'s that get a copy.
fn under_too(resolver: &HtmlSafeMarks, class: &str, key: &(String, String, bool)) -> bool {
    resolver.overriders(&key.0, &key.1, key.2).iter().any(|(name, _)| name == class)
}

/// The method a copy was made of.
pub(crate) fn of_twin(name: &str) -> Option<&str> {
    name.strip_prefix("rh_markup_")
}

/// What a model's or a plain class's marked method answers, as `(class, method, class method?)` with whether a view
/// may show it unescaped. One that answers markup here and text there keeps both for its other callers (a JSON value is
/// the text itself), and gets a copy for the view.
pub(super) fn apply_outside_helpers(app: &mut App, read: &dyn Fn(&App, &LibraryClass, &MethodDef) -> bool) -> Vec<((String, String, bool), bool)> {
    fn marks(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv: Some(_), method, args, .. } if method.as_str() == "html_safe" && args.is_empty());
        e.node.for_each_child(&mut |c| found = found || marks(c));
        found
    }
    /// Whether `e` calls one of `names` on its own object.
    fn calls_own(e: &Expr, names: &HashSet<Symbol>) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv, method, .. }
            if names.contains(method) && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
        e.node.for_each_child(&mut |c| found = found || calls_own(c, names));
        found
    }
    fn calls_super(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Super { .. });
        e.node.for_each_child(&mut |c| found = found || calls_super(c));
        found
    }
    let mut sites = Vec::new();
    // Those of one class that mark, and those that call one of them (`linked_name + title`).
    let mut class_sites = |methods: Vec<(Site, &MethodDef)>| {
        let mut names: HashSet<Symbol> = methods.iter().filter(|(_, m)| marks(&m.body)).map(|(_, m)| m.name.clone()).collect();
        while !names.is_empty() {
            let more: Vec<Symbol> =
                methods.iter().filter(|(_, m)| !names.contains(&m.name) && calls_own(&m.body, &names)).map(|(_, m)| m.name.clone()).collect();
            if more.is_empty() {
                break;
            }
            names.extend(more);
        }
        sites.extend(methods.into_iter().filter(|(_, m)| marks(&m.body) || calls_own(&m.body, &names)).map(|(site, _)| site));
    };
    for (m, model) in app.models.iter().enumerate() {
        class_sites(
            model
                .body
                .iter()
                .enumerate()
                .filter_map(|(i, item)| match item {
                    ModelBodyItem::Method { method, .. } => Some((Site::Model(m, i), method)),
                    _ => None,
                })
                .collect(),
        );
    }
    for (c, lc) in app.library_classes.iter().enumerate() {
        class_sites(lc.methods().enumerate().filter(|(_, m)| read(app, lc, m)).map(|(i, m)| (Site::Class(c, i), m)).collect());
    }
    if sites.is_empty() {
        return Vec::new();
    }
    let resolver = HtmlSafeMarks::of(app);
    let none = HashSet::default();
    let mut summaries: HashMap<Key, Kind> = HashMap::default();
    // Each round only adds markup, one call further from a mark.
    for _ in 0..=sites.len() {
        let mut next: HashMap<Key, Kind> = HashMap::default();
        for site in &sites {
            let (owner, method, host) = site.method(app, &resolver);
            let mut body = Body::of(app, &summaries, &none, owner, method, false);
            body.hosted(host, method);
            let kind = body.read_mixed(&mut method.body.clone());
            // A name on both sides of the class: which one a call reaches is not known here.
            next.entry((owner.clone(), method.name.clone())).and_modify(|k| if *k != kind { *k = Kind::Text }).or_insert(kind);
        }
        if next == summaries {
            break;
        }
        summaries = next;
    }
    let key_of = |site: Site| {
        let (owner, method, _) = site.method(app, &resolver);
        (owner.0.as_str().to_string(), method.name.as_str().to_string(), method.receiver == MethodReceiver::Class)
    };
    let whole = |site: Site, markup: bool| {
        let (owner, method, host) = site.method(app, &resolver);
        let mut body = Body::of(app, &summaries, &none, owner, method, markup);
        body.hosted(host, method);
        let mut e = method.body.clone();
        let kind = body.read_mixed(&mut e);
        (kind, e)
    };
    // Not of one that calls `super`, which would look for the copy's name in the parent, nor over a method of the app's.
    let copy_of = |site: Site| {
        let (owner, method, _) = site.method(app, &resolver);
        let name = method.name.as_str();
        let copy = twin_name(name);
        let (_, shown) = whole(site, true);
        (name.starts_with(|c: char| c.is_alphabetic() || c == '_') && !name.ends_with('=') && !calls_super(&shown) && !resolver.names_anywhere(&copy))
            .then(|| MethodDef { name: Symbol::from(copy), body: shown, ..method.clone() })
    };
    let mut answers = Vec::new();
    let mut out = Vec::new();
    for &site in &sites {
        let (kind, plain) = whole(site, false);
        // It calls a marked method and answers no markup: left as it was.
        if !matches!(kind, Kind::Markup | Kind::Mixed) && !marks(&site.method(app, &resolver).1.body) {
            continue;
        }
        // Text that is a number, or a literal with nothing to escape, is as good as markup.
        let safe = kind == Kind::Markup || kind == Kind::Mixed && whole(site, true).1 == plain;
        let twin = if kind == Kind::Mixed && !safe { copy_of(site) } else { None };
        answers.push((key_of(site), safe));
        out.push((site, Some(plain), twin));
    }
    // A class under a marked one may answer the name with text: each then gets a copy, and the object's own is called.
    let shared: &App = app;
    let defs_of = |owner: &str, name: &str, singleton: bool| -> Vec<&MethodDef> {
        let models = shared.models.iter().filter(|m| m.name.0.as_str() == owner).flat_map(|m| m.methods());
        let classes = shared.library_classes.iter().filter(|lc| lc.name.0.as_str() == owner).flat_map(|lc| lc.methods());
        models.chain(classes).filter(|m| m.name.as_str() == name && (m.receiver == MethodReceiver::Class) == singleton).collect()
    };
    // Written twice, and not marked both times: the later one answers, and which that is is not read here.
    for at in 0..answers.len() {
        let (key, _) = &answers[at];
        let marked = answers.iter().filter(|(k, safe)| k == key && *safe).count();
        let written = defs_of(&key.0, &key.1, key.2).len();
        if written > 1 && marked < written {
            answers[at].1 = false;
            out[at].2 = None;
        }
    }
    let site_of = |key: &(String, String, bool)| {
        if defs_of(&key.0, &key.1, key.2).len() != 1 {
            return None;
        }
        let is = |m: &MethodDef| m.name.as_str() == key.1 && (m.receiver == MethodReceiver::Class) == key.2;
        let model = shared.models.iter().enumerate().filter(|(_, m)| m.name.0.as_str() == key.0).find_map(|(m, model)| {
            let at = model.body.iter().position(|item| matches!(item, ModelBodyItem::Method { method, .. } if is(method)))?;
            Some(Site::Model(m, at))
        });
        model.or_else(|| {
            shared.library_classes.iter().enumerate().filter(|(_, lc)| lc.name.0.as_str() == key.0).find_map(|(c, lc)| {
                Some(Site::Class(c, lc.methods().position(|m| is(m) && read(shared, lc, m))?))
            })
        })
    };
    let shown: Vec<((String, String, bool), bool, Site)> = out
        .iter()
        .zip(&answers)
        .filter(|((_, _, twin), (_, safe))| *safe || twin.is_some())
        .map(|((site, _, _), (key, safe))| (key.clone(), *safe, *site))
        .collect();
    let mut escaping: Vec<((String, String, bool), MethodDef)> = Vec::new();
    for (key, safe, site) in shown {
        let is_safe = |owner: &str| answers.iter().any(|(k, safe)| *safe && k.0 == owner && k.1 == key.1 && k.2 == key.2);
        let under = resolver.overriders(&key.0, &key.1, key.2);
        if under.iter().all(|(_, definer)| safe && definer.as_deref().is_some_and(is_safe)) {
            continue;
        }
        let base = site.method(app, &resolver).1;
        let Some(copy) = copy_of(site) else { continue };
        if let Some((_, _, twin)) = out.iter_mut().find(|(s, _, _)| *s == site) {
            *twin = Some(copy);
        }
        for (class, definer) in under {
            // One further up than this class has its own turn.
            if definer.as_ref().is_some_and(|d| *d != class && resolver.definer(d, &key.1, key.2).as_ref() == Some(d) && under_too(&resolver, d, &key)) {
                continue;
            }
            let own = (class.clone(), key.1.clone(), key.2);
            let definer_name = definer.clone();
            let site = definer.filter(|d| *d == class).and_then(|_| site_of(&own));
            if let Some(copy) = site.and_then(&copy_of) {
                match out.iter_mut().find(|(s, _, _)| Some(*s) == site) {
                    Some((_, _, twin)) => *twin = Some(copy),
                    None => out.push((site.expect("copied above"), None, Some(copy))),
                }
            } else if base.params.is_empty()
                // An override that takes arguments would not get them.
                && defs_of(definer_name.as_deref().unwrap_or(&class), &key.1, key.2).iter().all(|m| m.params.is_empty() && m.block_param.is_none())
                && !resolver.names_anywhere(&twin_name(&key.1)) && !escaping.iter().any(|(k, _)| *k == own) {
                // Whatever answers there (an `attr_reader`, a module's method): its answer, escaped.
                let span = base.body.span;
                let send = |recv: Option<Expr>, name: &str| {
                    let mut e = Expr::new(span, ExprNode::Send { recv, method: Symbol::from(name), args: vec![], block: None, parenthesized: false });
                    e.ty = Some(Ty::Str);
                    e
                };
                let answer = send(Some(send(Some(Expr::new(span, ExprNode::SelfRef)), &key.1)), "to_s");
                escaping.push((own, MethodDef { name: Symbol::from(twin_name(&key.1)), body: escaped(answer), ..base.clone() }));
            }
        }
    }
    let out: Vec<_> = out.into_iter().map(|(site, plain, twin)| (site, plain, twin.as_ref().map(|_| key_of(site)), twin)).collect();
    // Added once every body is written: the sites are held by position, and a twin goes beside its original.
    let mut twins: Vec<(usize, MethodDef)> = Vec::new();
    for (site, plain, key, twin) in out {
        app.html_safe_twins.extend(key);
        match site {
            Site::Model(m, i) => {
                let body = &mut app.models[m].body;
                if let ModelBodyItem::Method { method, .. } = &mut body[i] {
                    if let Some(plain) = plain {
                        method.body = plain;
                    }
                }
                // At the end: the other sites are held by position.
                body.extend(twin.map(|method| ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: true }));
            }
            Site::Class(c, i) => {
                let class = &mut app.library_classes[c];
                if let Some(plain) = plain {
                    class.method_at_mut(i).body = plain;
                }
                twins.extend(twin.map(|twin| (c, twin)));
            }
        }
    }
    for (c, twin) in twins {
        app.library_classes[c].add_method(twin);
    }
    for (key, method) in escaping {
        let model = app.models.iter_mut().find(|m| m.name.0.as_str() == key.0);
        if let Some(model) = model {
            model.body.push(ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: true });
        } else if let Some(lc) = app.library_classes.iter_mut().find(|lc| lc.name.0.as_str() == key.0) {
            lc.add_method(method);
        } else {
            continue;
        }
        app.html_safe_twins.insert(key);
    }
    answers
}

/// One helper body (or template), read top to bottom: `vars` is what each local holds at the point reached.
struct Body<'a> {
    app: &'a App,
    summaries: &'a HashMap<Key, Kind>,
    module: &'a ClassId,
    /// The method read, whose `super` is the framework's helper of that name.
    name: Option<Symbol>,
    params: Vec<Symbol>,
    vars: HashMap<Symbol, Kind>,
    /// What calling a local that holds a lambda answers.
    lambdas: HashMap<Symbol, Kind>,
    /// Locals handed to `safe_join`: Arrays whose elements are escaped as they go in.
    joined: HashSet<Symbol>,
    /// What each `return` answers.
    returned: Kind,
    /// Whether the helper answers markup, so each value it returns is made so.
    markup: bool,
    host: Host<'a>,
    /// Outside a helper, what each local holds wherever it is read (`settle`).
    settled: Option<HashMap<Symbol, Kind>>,
    /// Which definition a model's method resolves to, for a helper that shows one.
    models: Option<&'a HtmlSafeMarks>,
}

/// The helper parameters with a default that no call in the app passes, as `(helper, parameter)`.
fn omitted_params(app: &App) -> HashSet<(Symbol, Symbol)> {
    let mut optional: HashMap<Symbol, Vec<(usize, Symbol, bool)>> = HashMap::default();
    for m in app.library_classes.iter().filter(|lc| app.helper_modules.contains(&lc.name)).flat_map(|lc| lc.methods()) {
        let given = m.params.iter().enumerate().filter(|(_, p)| p.default.is_some());
        optional.entry(m.name.clone()).or_default().extend(given.map(|(i, p)| (i, p.name.clone(), p.keyword)));
    }
    let mut omitted: HashSet<(Symbol, Symbol)> =
        optional.iter().flat_map(|(m, ps)| ps.iter().map(move |(_, p, _)| (m.clone(), p.clone()))).collect();
    fn walk(e: &Expr, optional: &HashMap<Symbol, Vec<(usize, Symbol, bool)>>, omitted: &mut HashSet<(Symbol, Symbol)>) {
        if let ExprNode::Send { method, args, .. } = &*e.node
            && let Some(params) = optional.get(method)
        {
            let opaque = args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. } | ExprNode::ForwardArgs));
            let names = |key: &Symbol| {
                args.last().is_some_and(|a| matches!(&*a.node, ExprNode::Hash { entries, .. }
                    if entries.iter().any(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value != key))
                        || entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value == key))))
            };
            for (at, name, keyword) in params {
                if opaque || (if *keyword { names(name) } else { args.len() > *at }) {
                    omitted.remove(&(method.clone(), name.clone()));
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, optional, omitted));
    }
    for m in app.library_classes.iter().flat_map(|lc| lc.methods()) {
        walk(&m.body, &optional, &mut omitted);
    }
    for view in &app.views {
        walk(&view.body, &optional, &mut omitted);
    }
    for action in app.controllers.iter().flat_map(|c| c.actions()) {
        walk(&action.body, &optional, &mut omitted);
    }
    omitted
}

pub(crate) fn apply(app: &mut App) {
    let omitted = omitted_params(app);
    let models = HtmlSafeMarks::of(app);
    let helpers: Vec<(usize, usize)> = app
        .library_classes
        .iter()
        .enumerate()
        // A class beside the helpers too: campfire's `Messages::AttachmentPresentation` builds what one of them answers.
        .flat_map(|(c, lc)| {
            let module = app.helper_modules.contains(&lc.name);
            let read = |m: &&MethodDef| module || super::html_safe::from_view_helper(&app.sources, m);
            lc.methods().enumerate().filter(move |(_, m)| read(m)).map(move |(m, _)| (c, m)).collect::<Vec<_>>()
        })
        .collect();
    let mut summaries: HashMap<Key, Kind> = HashMap::default();
    // A summary only ever moves towards markup, so this ends.
    loop {
        let mut next = HashMap::default();
        for &(c, m) in &helpers {
            let lc = &app.library_classes[c];
            let method = lc.method_at(m);
            let mut body = Body::of(app, &summaries, &omitted, &lc.name, method, false);
            body.models = Some(&models);
            let kind = body.read(&mut method.body.clone());
            let key = (lc.name.clone(), method.name.clone());
            // A name defined twice: which one a call reaches is not known here.
            let kind = match next.remove(&key) {
                Some(Kind::Markup) if kind == Kind::Markup => Kind::Markup,
                Some(_) => Kind::Text,
                None => kind,
            };
            next.insert(key, kind);
        }
        if next == summaries {
            break;
        }
        summaries = next;
    }
    // A template's own block writes page text, escaped as it goes; `{ text }` hands back a value.
    let capturing: HashSet<Symbol> = helpers
        .iter()
        .map(|&(c, m)| app.library_classes[c].method_at(m))
        .filter(|m| captures_yield(&m.body))
        .map(|m| m.name.clone())
        .collect();
    let page = ClassId(Symbol::from("Views"));
    let mut views: Vec<Expr> = app.views.iter().map(|v| v.body.clone()).collect();
    for view in &mut views {
        let mut body = Body::new(app, &summaries, &page);
        body.models = Some(&models);
        body.template(view, &capturing);
    }
    let mut rewritten = Vec::with_capacity(helpers.len());
    for &(c, m) in &helpers {
        let lc = &app.library_classes[c];
        let method = lc.method_at(m);
        let markup = summaries.get(&(lc.name.clone(), method.name.clone())) == Some(&Kind::Markup);
        let mut out = method.body.clone();
        let mut body = Body::of(app, &summaries, &omitted, &lc.name, method, markup);
        body.models = Some(&models);
        body.escape_value_blocks(&mut out, &capturing);
        body.read(&mut out);
        rewritten.push((c, m, out, markup));
    }
    for (view, body) in app.views.iter_mut().zip(views) {
        view.body = body;
    }
    for (c, m, out, markup) in rewritten {
        let lc = &mut app.library_classes[c];
        let owner = lc.name.0.as_str().to_string();
        let method = lc.method_at_mut(m);
        method.body = out;
        let name = method.name.clone();
        let singleton = method.receiver == MethodReceiver::Class;
        if markup {
            app.html_safe_whole_defs.insert((owner.clone(), name.as_str().to_string(), singleton));
            app.html_safe_method_defs.insert((owner.clone(), name.as_str().to_string(), singleton));
            app.html_safe_method_owners.insert((owner, name.as_str().to_string()));
            app.html_safe_methods.insert(name);
        }
    }
}

impl<'a> Body<'a> {
    fn new(app: &'a App, summaries: &'a HashMap<Key, Kind>, module: &'a ClassId) -> Self {
        Body {
            app,
            summaries,
            module,
            name: None,
            params: Vec::new(),
            vars: HashMap::default(),
            lambdas: HashMap::default(),
            joined: HashSet::default(),
            returned: Kind::Empty,
            markup: false,
            host: Host::Helper,
            settled: None,
            models: None,
        }
    }

    fn of(
        app: &'a App,
        summaries: &'a HashMap<Key, Kind>,
        omitted: &HashSet<(Symbol, Symbol)>,
        module: &'a ClassId,
        method: &MethodDef,
        markup: bool,
    ) -> Self {
        let mut body = Body::new(app, summaries, module);
        body.markup = markup;
        body.name = Some(method.name.clone());
        // An optional or rest positional shifts which argument binds which parameter by the call's arity.
        if method.params.iter().all(|p| p.keyword || (p.default.is_none() && !p.rest && !p.forwarding)) {
            body.params = method.params.iter().filter(|p| !p.keyword).map(|p| p.name.clone()).collect();
        }
        for p in &method.params {
            if let Some(default) = &p.default
                && omitted.contains(&(method.name.clone(), p.name.clone()))
            {
                let kind = body.kind(default);
                body.vars.insert(p.name.clone(), kind);
            }
        }
        joined_locals(&method.body, &mut body.joined);
        for p in &method.params {
            body.joined.remove(&p.name);
        }
        body
    }

    /// Escape text where the body joins it to markup, and answer what the body returns.
    fn read(&mut self, body: &mut Expr) -> Kind {
        match self.read_mixed(body) {
            // Its text returns are made markup too, once it is known to answer some.
            Kind::Mixed | Kind::Markup => Kind::Markup,
            Kind::Empty => Kind::Text,
            other => other,
        }
    }

    fn read_mixed(&mut self, body: &mut Expr) -> Kind {
        let tail = self.flow(body, true);
        tail.join(std::mem::replace(&mut self.returned, Kind::Empty))
    }

    fn hosted(&mut self, host: Host<'a>, method: &MethodDef) {
        self.host = host;
        if !self.framework_call("safe_join") {
            self.joined.clear();
        }
        self.settle(method);
    }

    /// Read each local as everything the method ever assigns it, at once. Not by following the flow, as a helper is read:
    /// here a wrong turn shows what a user typed as markup, where a helper's body was shown whole before.
    fn settle(&mut self, method: &MethodDef) {
        let mut writes = Writes::default();
        writes.collect(&method.body);
        writes.text.extend(method.params.iter().map(|p| p.name.clone()));
        writes.text.extend(method.block_param.iter().map(|p| p.name.clone()));
        writes.share();
        let mut held: HashMap<Symbol, Kind> = HashMap::default();
        // A kind only ever moves away from `Empty`, so this ends.
        loop {
            self.settled = Some(held.clone());
            let mut next: HashMap<Symbol, Kind> = HashMap::default();
            for (name, value) in &writes.values {
                let kind = if writes.text.contains(name) { Kind::Text } else { self.kind(value) };
                let before = next.remove(name).unwrap_or(Kind::Empty);
                next.insert(name.clone(), before.join(kind));
            }
            for name in &writes.added {
                // `out += text` escapes the text where `out` is markup.
                if let Some(kind) = next.get_mut(name).filter(|k| **k != Kind::Markup) {
                    *kind = kind.clone().join(Kind::Text);
                }
            }
            if next == held {
                break;
            }
            held = next;
        }
        // `""` that something was written to since is what was written.
        held.values_mut().filter(|k| **k == Kind::Empty).for_each(|k| *k = Kind::Text);
        self.settled = Some(held);
    }

    /// Whether a bare `name` is Action View's.
    fn framework_call(&self, name: &str) -> bool {
        match self.host {
            Host::Helper => self.app_helper(&Symbol::from(name)).is_none(),
            Host::Model(..) => false,
            Host::Class(marks, singleton) => marks.reaches_view_helper(self.module.0.as_str(), name, singleton),
        }
    }

    fn outside_helpers(&self) -> bool {
        !matches!(self.host, Host::Helper)
    }

    /// What a bare call answers outside a helper.
    fn own_call(&self, method: &Symbol, args: &[Expr]) -> Kind {
        if let Host::Model(marks, singleton) | Host::Class(marks, singleton) = self.host
            && self.summaries.contains_key(&(self.module.clone(), method.clone()))
        {
            // Not the class's other side of the name, nor one a class under this answers for itself.
            let own = marks.answers_alone(self.module.0.as_str(), method.as_str(), singleton);
            return if own { self.answered(self.module, method, args) } else { Kind::Text };
        }
        match self.host {
            Host::Class(marks, singleton)
                if answers_markup(method.as_str()) && marks.reaches_view_helper(self.module.0.as_str(), method.as_str(), singleton) =>
            {
                Kind::Markup
            }
            _ => Kind::Text,
        }
    }

    /// `tail`: whether the value of `e` is the method's.
    fn flow(&mut self, e: &mut Expr, tail: bool) -> Kind {
        match &mut *e.node {
            ExprNode::Seq { exprs } => {
                let last = exprs.len().saturating_sub(1);
                let mut kind = Kind::Empty;
                for (i, stmt) in exprs.iter_mut().enumerate() {
                    kind = self.flow(stmt, tail && i == last);
                }
                return kind;
            }
            ExprNode::Let { value, body, name, .. } => {
                let kind = self.flow(value, false);
                self.vars.insert(name.clone(), kind);
                return self.flow(body, tail);
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                self.flow(cond, false);
                let before = self.vars.clone();
                let then_kind = self.flow(then_branch, tail);
                let after_then = std::mem::replace(&mut self.vars, before);
                let else_kind = self.flow(else_branch, tail);
                self.merge(after_then, then_branch, else_branch, tail);
                return then_kind.join(else_kind);
            }
            ExprNode::Case { scrutinee, arms } => {
                self.flow(scrutinee, false);
                let before = self.vars.clone();
                let mut after = before.clone();
                let mut kind = Kind::Empty;
                for arm in arms {
                    self.vars = before.clone();
                    kind = kind.join(self.flow(&mut arm.body, tail));
                    after = join_vars(after, &self.vars);
                }
                self.vars = after;
                return kind;
            }
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                let before = self.vars.clone();
                let mut kind = self.flow(body, tail && else_branch.is_none());
                if let Some(value) = else_branch {
                    kind = self.flow(value, tail);
                }
                let mut after = self.vars.clone();
                for clause in rescues {
                    self.vars = before.clone();
                    kind = kind.join(self.flow(&mut clause.body, tail));
                    after = join_vars(after, &self.vars);
                }
                self.vars = after;
                if let Some(ensure) = ensure {
                    self.flow(ensure, false);
                }
                return kind;
            }
            ExprNode::Return { value } => {
                let kind = self.flow(value, false);
                if self.markup {
                    self.escape(value);
                }
                let before = std::mem::replace(&mut self.returned, Kind::Empty);
                self.returned = before.join(kind);
                return Kind::Empty;
            }
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                let name = name.clone();
                self.flow(value, false);
                if is_capture(&name) {
                    self.escape_captured(value);
                    self.vars.insert(name, Kind::Markup);
                } else {
                    writable(value);
                    if self.joined.contains(&name) {
                        self.escape_elements(value);
                    }
                    let kind = self.kind(value);
                    if let ExprNode::Lambda { body, .. } = &*value.node {
                        let kind = if self.outside_helpers() { Kind::Text } else { self.kind(body) };
                        self.lambdas.insert(name.clone(), kind);
                    }
                    self.vars.insert(name, kind);
                }
            }
            ExprNode::OpAssign { target: LValue::Var { name, .. }, op, value } => {
                let name = name.clone();
                let kind = self.flow(value, false);
                let held = self.held(&name);
                let kind = match op {
                    OpAssignOp::Add if held == Kind::Markup => {
                        self.escape(value);
                        Kind::Markup
                    }
                    OpAssignOp::OrOr => held.join(kind),
                    _ => Kind::Text,
                };
                self.vars.insert(name, kind);
            }
            ExprNode::Lambda { params, body, .. } => {
                let shadowed: Vec<(Symbol, Option<Kind>)> = params.iter().map(|p| (p.clone(), self.vars.get(p).cloned())).collect();
                for p in params.iter() {
                    self.vars.entry(p.clone()).or_insert(Kind::Text);
                }
                // The block may run again after what it assigned, or not at all.
                let before = self.vars.clone();
                self.flow(&mut body.clone(), false);
                self.vars = join_vars(before.clone(), &self.vars);
                self.flow(body, false);
                self.vars = join_vars(before, &self.vars);
                for (p, kind) in shadowed {
                    match kind {
                        Some(kind) => self.vars.insert(p, kind),
                        None => self.vars.remove(&p),
                    };
                }
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                if let Some(recv) = recv {
                    self.flow(recv, false);
                }
                for arg in args.iter_mut() {
                    self.flow(arg, false);
                }
                if let Some(block) = block {
                    // `inject("".html_safe) { |acc, x| acc + … }`: the accumulator is what it was given, then what the block answers.
                    let accumulates = accumulator(method.as_str()).filter(|_| args.first().is_some_and(|a| self.kind(a) == Kind::Markup));
                    let shadowed = match (&accumulates, &*block.node) {
                        (Some(at), ExprNode::Lambda { params, .. }) => params.get(*at).cloned(),
                        _ => None,
                    };
                    let outer = shadowed.as_ref().map(|p| self.vars.insert(p.clone(), Kind::Markup));
                    self.flow(block, false);
                    if answers_block(method.as_str())
                        && let ExprNode::Lambda { body, .. } = &mut *block.node
                        && matches!(self.kind(body), Kind::Markup | Kind::Mixed)
                        && !self.outside_helpers()
                    {
                        self.escape(body);
                    }
                    if accumulates.is_some()
                        && !self.outside_helpers()
                        && method.as_str() != "each_with_object"
                        && let ExprNode::Lambda { body, .. } = &mut *block.node
                    {
                        self.escape(body);
                    }
                    if let (Some(p), Some(outer)) = (shadowed, outer) {
                        match outer {
                            Some(kind) => self.vars.insert(p, kind),
                            None => self.vars.remove(&p),
                        };
                    }
                }
                self.escape_operands(e);
            }
            node => node.for_each_child_mut(&mut |c| {
                self.flow(c, false);
            }),
        }
        let kind = self.kind(e);
        if tail && self.markup {
            self.escape(e);
        }
        kind
    }

    /// Where two branches meet: a local one of them made markup and the other left as text is escaped in the other
    /// (`label = content_tag(:b, label) if bold`), since what follows reads it as one or the other.
    fn merge(&mut self, after_then: HashMap<Symbol, Kind>, then_branch: &mut Expr, else_branch: &mut Expr, tail: bool) {
        let after_else = self.vars.clone();
        let mut names: Vec<&Symbol> = after_then.keys().chain(after_else.keys()).collect();
        names.sort_unstable();
        names.dedup();
        for name in names {
            let (a, b) = (after_then.get(name), after_else.get(name));
            let of = |kind: Option<&Kind>| kind.cloned().unwrap_or_else(|| self.held(name));
            let (a, b) = (of(a), of(b));
            let joined = a.clone().join(b.clone());
            // The value of a tail branch is the method's: nothing reads the local after it.
            // Nor outside a helper, where a local is one thing throughout (`settle`).
            if joined == Kind::Mixed && !tail && !self.outside_helpers() && (a == Kind::Markup) != (b == Kind::Markup) {
                let text_side = if a == Kind::Markup { &mut *else_branch } else { &mut *then_branch };
                if leaves(text_side) {
                    self.vars.insert(name.clone(), if a == Kind::Markup { a } else { b });
                    continue;
                }
                let span = text_side.span;
                let var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
                let escape = Expr::new(
                    span,
                    ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: name.clone() }, value: escaped(var) },
                );
                let old = std::mem::replace(text_side, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
                let mut exprs = match *old.node {
                    ExprNode::Seq { exprs } => exprs,
                    ExprNode::Lit { value: Literal::Nil } => Vec::new(),
                    node => vec![Expr { node: Box::new(node), ..old }],
                };
                exprs.push(escape);
                *text_side.node = ExprNode::Seq { exprs };
                self.vars.insert(name.clone(), Kind::Markup);
            } else {
                self.vars.insert(name.clone(), joined);
            }
        }
    }

    fn held(&self, name: &Symbol) -> Kind {
        if let Some(settled) = &self.settled {
            return settled.get(name).cloned().unwrap_or(Kind::Text);
        }
        match self.vars.get(name) {
            Some(kind) => kind.clone(),
            None => match self.params.iter().position(|p| p == name) {
                Some(at) => Kind::Given(vec![at]),
                None => Kind::Text,
            },
        }
    }

    /// A template: what each `<%= … %>` joins is escaped as in a helper, and one that answers markup on some path is
    /// marked, its text paths escaped, as the walker escapes or passes a tag's value whole.
    fn template(&mut self, e: &mut Expr, capturing: &HashSet<Symbol>) {
        self.escape_value_blocks(e, capturing);
        self.tags(e);
    }

    /// Marks a shown value that answers markup on some path, its text escaped, and says whether it did.
    fn mark_shown(&mut self, shown: &mut Expr) -> bool {
        // Not `render(@posts) || "No posts"`, which the walker writes as the collection and what it answers when empty.
        let rendered = |e: &Expr| matches!(&*unwrapped(e).node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "render");
        let chooses = matches!(&*unwrapped(shown).node, ExprNode::BoolOp { left, .. } if !rendered(left));
        let picks = chooses || matches!(&*unwrapped(shown).node, ExprNode::If { .. });
        let joins = matches!(&*unwrapped(shown).node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "safe_join");
        let marks = (picks
            && match self.kind(shown) {
                Kind::Mixed => true,
                // The walker writes an `if` whose every path is a tag itself, but not one an app helper answers.
                Kind::Markup => chooses || self.calls_markup_helper(shown),
                _ => false,
            })
            || (joins && self.app_helper(&Symbol::from("safe_join")).is_none());
        if marks {
            self.flow(shown, false);
            text_or_markup(shown, &|e| self.kind(e));
            self.escape(shown);
            raw_marks(shown);
            let span = shown.span;
            let inner = std::mem::replace(shown, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
            *shown = Expr::new(
                span,
                ExprNode::Send { recv: None, method: Symbol::from("raw"), args: vec![inner], block: None, parenthesized: true },
            );
            shown.ty = Some(Ty::Str);
        }
        marks
    }

    fn tags(&mut self, e: &mut Expr) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &mut *e.node
            && name.as_str() == "_buf"
            && let ExprNode::Send { recv: Some(_), method, args, .. } = &mut *value.node
            && method.as_str() == "+"
            && let [shown] = args.as_mut_slice()
        {
            let shown = match &mut *shown.node {
                ExprNode::Send { recv: Some(inner), method, args, block: None, .. } if method.as_str() == "to_s" && args.is_empty() => inner,
                _ => shown,
            };
            if self.mark_shown(shown) {
                return;
            }
        }
        // A tag helper's block that answers its content shows it as a tag would.
        if let ExprNode::Send { recv, method, block: Some(block), .. } = &mut *e.node
            && let ExprNode::Lambda { body, .. } = &mut *block.node
            && !writes_template(body)
            && match recv.as_ref().map(|r| &*r.node) {
                None => {
                    matches!(method.as_str(), "content_tag" | "button_tag" | "label_tag" | "link_to" | "button_to") && self.app_helper(method).is_none()
                }
                // Not a builder of the app's own class, whose method may read what the block answers.
                Some(_) => {
                    recv.as_ref().is_some_and(|r| self.tag_builder(r))
                        || matches!(method.as_str(), "button" | "label")
                            && matches!(recv.as_ref().and_then(|r| r.ty.as_ref()), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActionView::Helpers::FormBuilder")
                }
            }
        {
            let shown = match &mut *body.node {
                ExprNode::Seq { exprs } => exprs.last_mut(),
                _ => Some(body),
            };
            if shown.is_some_and(|shown| self.mark_shown(shown)) {
                return;
            }
        }
        e.node.for_each_child_mut(&mut |c| self.tags(c));
    }

    fn kind(&self, e: &Expr) -> Kind {
        // Not read into, outside a helper: `next`, `break`, a shadowed name or `fetch`'s own value would each answer past it.
        if self.outside_helpers() && matches!(&*e.node, ExprNode::Send { block: Some(_), .. }) {
            return Kind::Text;
        }
        match &*e.node {
            ExprNode::Lit { value: Literal::Nil } => Kind::Empty,
            ExprNode::Lit { value: Literal::Str { value } } if value.is_empty() => Kind::Empty,
            ExprNode::Var { name, .. } => self.held(name),
            ExprNode::Seq { exprs } => exprs.last().map_or(Kind::Empty, |last| self.kind(last)),
            ExprNode::Let { body, .. } => self.kind(body),
            ExprNode::Cast { value, .. } | ExprNode::Assign { value, .. } => self.kind(value),
            // Left through `each_return`, not through the value of the statement.
            ExprNode::Return { .. } | ExprNode::Raise { .. } | ExprNode::Next { .. } | ExprNode::Break { .. } => Kind::Empty,
            ExprNode::If { then_branch, else_branch, .. } => self.kind(then_branch).join(self.kind(else_branch)),
            ExprNode::Case { arms, .. } => arms.iter().fold(Kind::Empty, |kind, arm| kind.join(self.kind(&arm.body))),
            ExprNode::BoolOp { op: BoolOpKind::Or, left, right, .. } => self.kind(left).join(self.kind(right)),
            ExprNode::BoolOp { op: BoolOpKind::And, right, .. } => self.kind(right),
            ExprNode::RescueModifier { expr, fallback } => self.kind(expr).join(self.kind(fallback)),
            ExprNode::BeginRescue { body, rescues, else_branch, .. } => {
                let value = else_branch.as_deref().unwrap_or(body);
                rescues.iter().fold(self.kind(value), |kind, clause| kind.join(self.kind(&clause.body)))
            }
            ExprNode::Super { .. } if !self.outside_helpers() && self.name.as_ref().is_some_and(|name| answers_markup(name.as_str())) => Kind::Markup,
            // A template's block writes its own page text, escaped as it goes.
            ExprNode::Yield { .. } if !self.outside_helpers() => Kind::Markup,
            ExprNode::Send { recv: Some(recv), method, args, .. }
                if method.as_str() == "call" && matches!(&*recv.node, ExprNode::Var { name, .. } if self.lambdas.contains_key(name)) =>
            {
                let ExprNode::Var { name, .. } = &*recv.node else { unreachable!() };
                match &self.lambdas[name] {
                    // Its parameters are not this method's.
                    Kind::Given(_) => Kind::Text,
                    kind if args.is_empty() || *kind == Kind::Markup => kind.clone(),
                    _ => Kind::Text,
                }
            }
            ExprNode::Send { recv: Some(_), method, block: Some(block), .. } if answers_block(method.as_str()) => match &*block.node {
                ExprNode::Lambda { body, .. } if matches!(self.kind(body), Kind::Markup | Kind::Mixed) => Kind::Markup,
                _ => Kind::Text,
            },
            ExprNode::Send { recv, method, args, .. } => self.call(recv.as_ref(), method, args),
            _ => Kind::Text,
        }
    }

    fn call(&self, recv: Option<&Expr>, method: &Symbol, args: &[Expr]) -> Kind {
        let name = method.as_str();
        let framework = |name: &str| if answers_markup(name) { Kind::Markup } else { Kind::Text };
        let Some(recv) = recv.filter(|r| !matches!(&*r.node, ExprNode::SelfRef)) else {
            if self.outside_helpers() {
                return self.own_call(method, args);
            }
            return match self.app_helper(method) {
                Some(owner) => self.answered(&owner, method, args),
                None => framework(name),
            };
        };
        if let ExprNode::Const { path } = &*recv.node {
            let module = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
            if module == "ActionView::ViewHelpers" {
                return framework(name);
            }
            if module.starts_with("Views::") {
                return Kind::Markup;
            }
            if module == "ERB::Util" && matches!(name, "html_escape" | "h" | "html_escape_once") {
                return Kind::Markup;
            }
            if module == "ActiveSupport" && name == "presence" {
                return args.first().map_or(Kind::Text, |a| self.kind(a));
            }
            let module = ClassId(Symbol::from(module));
            if self.app.helper_modules.contains(&module) {
                return self.answered(&module, method, args);
            }
        }
        if self.tag_builder(recv) {
            return Kind::Markup;
        }
        if is_view_context(recv) {
            return match self.app.helper_method_index.get(method) {
                Some(owner) => self.answered(owner, method, args),
                None => framework(name),
            };
        }
        if let Some(Ty::Class { id, .. }) = &recv.ty
            && self.summaries.contains_key(&(id.clone(), method.clone()))
        {
            if let Host::Model(marks, _) | Host::Class(marks, _) = self.host
                && !marks.answers_alone(id.0.as_str(), name, matches!(&*recv.node, ExprNode::Const { .. }))
            {
                return Kind::Text;
            }
            return self.answered(id, method, args);
        }
        match name {
            "html_safe" if args.is_empty() => Kind::Markup,
            "to_s" | "dup" | "freeze" | "itself" | "presence" => self.kind(recv),
            _ if accumulator(name).is_some() && args.first().is_some_and(|a| self.kind(a) == Kind::Markup) => Kind::Markup,
            _ if keeps_mark(name) => match self.kind(recv) {
                Kind::Markup => Kind::Markup,
                _ => Kind::Text,
            },
            // A model's method that marked its result, which `lower::html_safe` recorded.
            _ if matches!(&recv.ty, Some(Ty::Class { id, .. })
                if self.app.html_safe_method_owners.contains(&(id.0.as_str().to_string(), name.to_string()))
                    && self.models.is_none_or(|m| m.resolves_marked(id.0.as_str(), name, matches!(&*recv.node, ExprNode::Const { .. })))) =>
            {
                Kind::Markup
            }
            _ => Kind::Text,
        }
    }

    /// The bare `tag` of `tag.div`.
    fn tag_builder(&self, recv: &Expr) -> bool {
        let shadowed = match self.host {
            Host::Helper => false,
            Host::Model(..) => true,
            Host::Class(marks, singleton) => !marks.reaches_view_helper(self.module.0.as_str(), "tag", singleton),
        };
        !shadowed &&
        matches!(&*recv.node, ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "tag" && args.is_empty())
            && self.app_helper(&Symbol::from("tag")).is_none()
    }

    /// The helper module a bare call reaches: its own before another's.
    fn app_helper(&self, method: &Symbol) -> Option<ClassId> {
        let own = (self.module.clone(), method.clone());
        if self.summaries.contains_key(&own) {
            return Some(own.0);
        }
        self.app.helper_method_index.get(method).cloned()
    }

    fn answered(&self, owner: &ClassId, method: &Symbol, args: &[Expr]) -> Kind {
        match self.summaries.get(&(owner.clone(), method.clone())) {
            Some(Kind::Markup) => Kind::Markup,
            Some(Kind::Given(at)) if at.iter().all(|&i| args.get(i).is_some_and(|a| self.kind(a) == Kind::Markup)) => Kind::Markup,
            _ => Kind::Text,
        }
    }

    /// Escape the text a call joins to marked markup.
    fn escape_operands(&self, e: &mut Expr) {
        let ExprNode::Send { recv, method, args, .. } = &mut *e.node else { return };
        let name = method.as_str();
        let framework = recv.as_ref().map_or(!self.outside_helpers() || self.framework_call(name), |r| matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|p| p.as_str() == "ViewHelpers")));
        if framework && name == "html_escape" && args.len() == 1 && self.kind(&args[0]) == Kind::Markup {
            let inner = args.pop().expect("checked above");
            *e = inner;
            return;
        }
        if framework && name == "safe_join" && self.app_helper(method).is_none() {
            let mut args = args.iter_mut();
            if let Some(parts) = args.next()
                && !matches!(&*parts.node, ExprNode::Var { name, .. } if self.joined.contains(name))
            {
                self.escape_elements(parts);
            }
            args.for_each(|separator| self.escape(separator));
            return;
        }
        let Some(recv) = recv else { return };
        if matches!(name, "<<" | "push" | "append" | "unshift" | "prepend") && matches!(&*recv.node, ExprNode::Var { name, .. } if self.joined.contains(name)) {
            args.iter_mut().for_each(|part| self.escape(part));
        } else if keeps_mark(name) {
            writable(recv);
            if name != "safe_concat" && self.kind(recv) == Kind::Markup {
                args.iter_mut().for_each(|arg| self.escape_format(arg));
            }
        }
    }

    /// `X.to_s`, or `_cap + X.to_s` where the block appended.
    fn escape_captured(&self, value: &mut Expr) {
        match &mut *value.node {
            ExprNode::Send { recv: Some(recv), method, .. }
                if method.as_str() == "+" && matches!(&*recv.node, ExprNode::Var { name, .. } if is_capture(name)) => {}
            _ => self.escape(value),
        }
    }

    /// What `%` is given: an Array's elements and a Hash's values, never a number a format needs.
    fn escape_format(&self, arg: &mut Expr) {
        match &mut *arg.node {
            ExprNode::Array { elements, .. } => elements.iter_mut().for_each(|e| self.escape_format(e)),
            ExprNode::Hash { entries, .. } => entries.iter_mut().for_each(|(_, v)| self.escape_format(v)),
            _ if matches!(&arg.ty, Some(Ty::Int | Ty::Float)) => {}
            _ => self.escape(arg),
        }
    }

    /// `compact_blank` drops a `false`, which escaped is the text "false".
    fn escape_unless_false(&self, e: &mut Expr) {
        match &mut *e.node {
            ExprNode::Lit { value: Literal::Bool { .. } } => {}
            ExprNode::BoolOp { op: BoolOpKind::And, right, .. } => self.escape_unless_false(right),
            ExprNode::Array { .. } => self.escape_elements(e),
            ExprNode::Splat { value } => self.escape_elements(value),
            _ => self.escape(e),
        }
    }

    /// The parts `safe_join` is handed: each escaped where it is written, or on the way in where it is not seen.
    fn escape_elements(&self, parts: &mut Expr) {
        match &mut *parts.node {
            ExprNode::Array { elements, .. } => elements.iter_mut().for_each(|e| match &mut *e.node {
                ExprNode::Array { .. } => self.escape_elements(e),
                ExprNode::Splat { value } => self.escape_elements(value),
                _ => self.escape(e),
            }),
            ExprNode::If { then_branch, else_branch, .. } => {
                self.escape_elements(then_branch);
                self.escape_elements(else_branch);
            }
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "compact_blank" && args.is_empty() => {
                match &mut *recv.node {
                    ExprNode::Array { elements, .. } => elements.iter_mut().for_each(|e| self.escape_unless_false(e)),
                    _ => self.escape_elements(recv),
                }
            }
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                if matches!(method.as_str(), "compact" | "flatten" | "reverse" | "to_a") && args.is_empty() =>
            {
                self.escape_elements(recv);
            }
            ExprNode::Send { recv: Some(_), method, block: Some(block), .. }
                if matches!(method.as_str(), "map" | "collect" | "filter_map") && matches!(&*block.node, ExprNode::Lambda { .. }) =>
            {
                let ExprNode::Lambda { body, .. } = &mut *block.node else { unreachable!() };
                self.escape(body);
            }
            _ => {
                let span = parts.span;
                let part = Symbol::from("part");
                let item = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: part.clone() });
                let block = Expr::new(
                    span,
                    ExprNode::Lambda {
                        params: vec![part],
                        rest_param: None,
                        extra_params: Vec::new(),
                        block_param: None,
                        block_locals: Vec::new(),
                        body: escaped(item),
                        block_style: crate::expr::BlockStyle::Brace,
                    },
                );
                let whole = std::mem::replace(parts, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
                *parts = Expr::new(
                    span,
                    ExprNode::Send { recv: Some(whole), method: Symbol::from("map"), args: vec![], block: Some(block), parenthesized: false },
                );
            }
        }
    }

    /// Make every value `e` can answer markup.
    fn escape(&self, e: &mut Expr) {
        match self.kind(e) {
            Kind::Empty | Kind::Markup => return,
            Kind::Mixed | Kind::Text | Kind::Given(_) => {}
        }
        match &mut *e.node {
            ExprNode::Seq { exprs } => {
                if let Some(last) = exprs.last_mut() {
                    self.escape(last);
                }
            }
            ExprNode::Let { body, .. } => self.escape(body),
            ExprNode::If { then_branch, else_branch, .. } => {
                self.escape(then_branch);
                self.escape(else_branch);
            }
            ExprNode::Case { arms, .. } => arms.iter_mut().for_each(|arm| self.escape(&mut arm.body)),
            ExprNode::BeginRescue { body, rescues, else_branch, .. } => {
                self.escape(else_branch.as_deref_mut().unwrap_or(body));
                rescues.iter_mut().for_each(|clause| self.escape(&mut clause.body));
            }
            // Not `text || markup`: escaped text is a String even where the text was nil.
            ExprNode::BoolOp { op: BoolOpKind::Or, left, right, .. } if matches!(self.kind(left), Kind::Markup | Kind::Empty) => {
                self.escape(right);
            }
            ExprNode::Lit { value: Literal::Str { value } } if !value.contains(['<', '>', '&', '"', '\'']) => {}
            _ if self.outside_helpers() && matches!(&e.ty, Some(Ty::Int | Ty::Float)) => {}
            _ => {
                let inner = std::mem::replace(e, Expr::new(e.span, ExprNode::Seq { exprs: vec![] }));
                *e = escaped(inner);
            }
        }
    }

    fn calls_markup_helper(&self, e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. }
            if self.app_helper(method).is_some_and(|owner| self.answered(&owner, method, args) == Kind::Markup));
        e.node.for_each_child(&mut |c| found = found || self.calls_markup_helper(c));
        found
    }

    fn escape_value_blocks(&self, e: &mut Expr, capturing: &HashSet<Symbol>) {
        e.node.for_each_child_mut(&mut |c| self.escape_value_blocks(c, capturing));
        if let ExprNode::Send { recv: None, method, block: Some(block), .. } = &mut *e.node
            && capturing.contains(method)
            && let ExprNode::Lambda { body, .. } = &mut *block.node
            && !writes_template(body)
        {
            self.escape(body);
        }
    }
}

/// `"<b>".html_safe` is a new String in Rails, one a helper then writes to. Not the literal itself, which is frozen.
fn writable(e: &mut Expr) {
    if let ExprNode::Send { recv: Some(literal), method, args, .. } = &mut *e.node
        && method.as_str() == "html_safe"
        && args.is_empty()
        && matches!(&*literal.node, ExprNode::Lit { value: Literal::Str { .. } })
    {
        literal.set_hint(Some(crate::expr::IrHint::MutableStringLiteral));
    }
}

/// `title.presence || tag.i("none")` with its text escaped alone: `escaped_or_nil(title.presence) || tag.i("none")`.
/// Not an `if` over the text, which would read it twice.
fn text_or_markup(e: &mut Expr, kind: &dyn Fn(&Expr) -> Kind) {
    let e = match &mut *e.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &mut exprs[0],
        _ => e,
    };
    if let ExprNode::If { then_branch, else_branch, .. } = &mut *e.node {
        text_or_markup(then_branch, kind);
        text_or_markup(else_branch, kind);
        return;
    }
    // The inner one first, which makes the right side markup whole: `a || (b || tag)`.
    if let ExprNode::BoolOp { right, .. } = &mut *e.node {
        text_or_markup(right, kind);
    }
    if let ExprNode::BoolOp { op: BoolOpKind::Or, left, right, .. } = &mut *e.node
        && !matches!(kind(left), Kind::Markup | Kind::Empty | Kind::Mixed)
        && kind(right) == Kind::Markup
    {
        let span = left.span;
        let text = std::mem::replace(left, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
        let helpers = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] });
        left.node = Box::new(ExprNode::Send { recv: Some(helpers), method: Symbol::from("escaped_or_nil"), args: vec![text], block: None, parenthesized: true });
        left.ty = Some(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
    }
}

/// `x.html_safe` as `raw(x)`: a String has no `html_safe` on Spinel.
fn raw_marks(e: &mut Expr) {
    e.node.for_each_child_mut(&mut |c| raw_marks(c));
    if let ExprNode::Send { recv: recv @ Some(_), method, args, block: None, .. } = &mut *e.node
        && method.as_str() == "html_safe"
        && args.is_empty()
    {
        args.extend(recv.take());
        *method = Symbol::from("raw");
        e.ty = Some(Ty::Str);
    }
}

fn escaped(e: Expr) -> Expr {
    let span = e.span;
    let helpers = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] });
    let text = if matches!(e.ty, Some(Ty::Str)) || matches!(&*e.node, ExprNode::Send { recv: Some(_), method, args, .. } if method.as_str() == "to_s" && args.is_empty()) {
        e
    } else {
        Expr::new(span, ExprNode::Send { recv: Some(e), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false })
    };
    let mut out = Expr::new(
        span,
        ExprNode::Send { recv: Some(helpers), method: Symbol::from("html_escape"), args: vec![text], block: None, parenthesized: true },
    );
    out.ty = Some(Ty::Str);
    out
}

/// Whether the helper puts what its block answers into markup (`capture_inline`'s `_cap = yield`).
fn captures_yield(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, value } if is_capture(name) && yields(value));
    e.node.for_each_child(&mut |c| found = found || captures_yield(c));
    found
}

fn yields(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Yield { .. } => true,
        ExprNode::Send { recv: Some(recv), method, .. } if method.as_str() == "to_s" => yields(recv),
        _ => false,
    }
}

/// Whether a block is template text: it writes ERB's buffer.
fn writes_template(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == "_buf");
    e.node.for_each_child(&mut |c| found = found || writes_template(c));
    found
}

/// Methods that answer what their block does: a cache (`cache.fetch(key) { … }`) and the ones that wrap a call.
fn answers_block(method: &str) -> bool {
    matches!(
        method,
        "fetch" | "then" | "yield_self" | "with_locale" | "use_zone" | "instrument" | "benchmark" | "synchronize" | "transaction" | "silence"
    )
}

/// The view a class beside the helpers was handed, by the names one goes by.
fn is_view_context(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            matches!(method.as_str(), "context" | "view_context" | "helpers" | "view" | "template")
        }
        ExprNode::Ivar { name } => matches!(name.as_str(), "context" | "view_context" | "view" | "template"),
        _ => false,
    }
}

/// Which block parameter carries a fold's value: `inject(memo) { |memo, x| … }`.
fn accumulator(method: &str) -> Option<usize> {
    match method {
        "inject" | "reduce" => Some(0),
        "each_with_object" => Some(1),
        _ => None,
    }
}

fn join_vars(mut a: HashMap<Symbol, Kind>, b: &HashMap<Symbol, Kind>) -> HashMap<Symbol, Kind> {
    for (name, kind) in b {
        let joined = match a.remove(name) {
            Some(before) => before.join(kind.clone()),
            None => kind.clone(),
        };
        a.insert(name.clone(), joined);
    }
    a
}

/// The locals a body hands to `safe_join` as they are.
fn joined_locals(e: &Expr, out: &mut HashSet<Symbol>) {
    if let ExprNode::Send { method, args, .. } = &*e.node
        && method.as_str() == "safe_join"
        && let Some(ExprNode::Var { name, .. }) = args.first().map(|a| &*a.node)
    {
        out.insert(name.clone());
    }
    e.node.for_each_child(&mut |c| joined_locals(c, out));
}

/// What a method writes to its locals, its blocks included.
#[derive(Default)]
struct Writes {
    values: Vec<(Symbol, Expr)>,
    /// Appended to by `+=`.
    added: Vec<Symbol>,
    /// Given a value not read here (a block's parameter), or changed in place by a method that drops the mark.
    text: HashSet<Symbol>,
    aliases: Vec<(Symbol, Symbol)>,
}

/// What may be called on a local without its losing the mark, or taking text unescaped.
const KEEPS_LOCAL: &[&str] = &[
    "<<", "concat", "safe_concat", "+", "%", "*", "[]", "to_s", "to_str", "html_safe", "html_safe?", "dup", "freeze", "itself", "presence", "blank?",
    "present?", "empty?", "nil?", "length", "size", "bytesize", "==", "!=", "include?", "start_with?", "end_with?", "to_json", "is_a?",
];

/// What a local may be given to as an argument, and is only read there.
const READS_ARGUMENT: &[&str] = &[
    "<<", "concat", "safe_concat", "+", "%", "==", "!=", "safe_join", "raw", "html_escape", "h", "content_tag", "link_to", "button_to", "puts", "p",
];

impl Writes {
    /// The locals whose own object `e` may answer: `out`, `out << "x"`, `a || b`.
    fn same_object<'e>(e: &'e Expr, out: &mut Vec<&'e Symbol>) {
        match &*e.node {
            ExprNode::Var { name, .. } => out.push(name),
            ExprNode::Send { recv: Some(recv), method, block: None, .. }
                if matches!(method.as_str(), "<<" | "concat" | "safe_concat" | "itself" | "freeze" | "presence" | "html_safe" | "to_s" | "to_str") =>
            {
                Self::same_object(recv, out);
            }
            ExprNode::Seq { exprs } => exprs.last().into_iter().for_each(|e| Self::same_object(e, out)),
            ExprNode::Assign { target, value } => {
                if let LValue::Var { name, .. } = target {
                    out.push(name);
                }
                Self::same_object(value, out);
            }
            ExprNode::Let { body, .. } => Self::same_object(body, out),
            ExprNode::Cast { value, .. } => Self::same_object(value, out),
            ExprNode::If { then_branch, else_branch, .. } => {
                Self::same_object(then_branch, out);
                Self::same_object(else_branch, out);
            }
            ExprNode::Case { arms, .. } => arms.iter().for_each(|arm| Self::same_object(&arm.body, out)),
            ExprNode::BoolOp { left, right, .. } => {
                Self::same_object(left, out);
                Self::same_object(right, out);
            }
            _ => {}
        }
    }

    /// Two names for one object: what is written through either is written to both.
    fn share(&mut self) {
        loop {
            let before = self.text.len();
            for (a, b) in &self.aliases {
                if self.text.contains(a) || self.text.contains(b) {
                    self.text.insert(a.clone());
                    self.text.insert(b.clone());
                }
            }
            if self.text.len() == before {
                break;
            }
        }
    }

    /// A local given away: whoever holds it can write to it.
    fn handed_over(&mut self, e: &Expr) {
        let mut held = Vec::new();
        Self::same_object(e, &mut held);
        self.text.extend(held.into_iter().cloned());
        match &*e.node {
            ExprNode::Array { elements, .. } => elements.iter().for_each(|e| self.handed_over(e)),
            ExprNode::Hash { entries, .. } => entries.iter().for_each(|(_, v)| self.handed_over(v)),
            ExprNode::Splat { value } | ExprNode::KeywordSplat { value } => self.handed_over(value),
            _ => {}
        }
    }

    fn collect(&mut self, e: &Expr) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                self.values.push((name.clone(), value.clone()));
                let mut held = Vec::new();
                Self::same_object(value, &mut held);
                self.aliases.extend(held.into_iter().map(|other| (name.clone(), other.clone())));
                // `list = [out]` holds it too.
                if matches!(&*value.node, ExprNode::Array { .. } | ExprNode::Hash { .. }) {
                    self.handed_over(value);
                }
            }
            ExprNode::Let { name, value, .. } => self.values.push((name.clone(), value.clone())),
            ExprNode::OpAssign { target: LValue::Var { name, .. }, op, value } => match op {
                OpAssignOp::Add => self.added.push(name.clone()),
                OpAssignOp::OrOr => self.values.push((name.clone(), value.clone())),
                _ => {
                    self.text.insert(name.clone());
                }
            },
            ExprNode::MultiAssign { targets, .. } => self.text.extend(targets.iter().filter_map(|t| match t {
                LValue::Var { name, .. } => Some(name.clone()),
                _ => None,
            })),
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
                self.text.extend(params.iter().chain(rest_param).chain(block_param).chain(block_locals).cloned());
                self.text.extend(extra_params.iter().map(|p| p.name.clone()));
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                let name = method.as_str();
                // Its own object, changed only by what escapes: any other method, or a block, may put text into it.
                if let Some(recv) = recv
                    && (block.is_some() || !KEEPS_LOCAL.contains(&name))
                {
                    let mut held = Vec::new();
                    Self::same_object(recv, &mut held);
                    self.text.extend(held.into_iter().cloned());
                }
                if !READS_ARGUMENT.contains(&name) {
                    args.iter().for_each(|a| self.handed_over(a));
                }
            }
            ExprNode::Yield { args } => args.iter().for_each(|a| self.handed_over(a)),
            ExprNode::Assign { target: LValue::Ivar { .. } | LValue::Attr { .. } | LValue::Index { .. } | LValue::Const { .. }, value } => self.handed_over(value),
            _ => {}
        }
        e.node.for_each_child(&mut |c| self.collect(c));
    }
}

/// Whether a branch ends the method, so nothing after it reads what it left.
fn leaves(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Return { .. } | ExprNode::Raise { .. } => true,
        ExprNode::Seq { exprs } => exprs.last().is_some_and(leaves),
        _ => false,
    }
}

fn unwrapped(e: &Expr) -> &Expr {
    match &*e.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => unwrapped(&exprs[0]),
        _ => e,
    }
}

/// The accumulators `lower::capture_inline` names.
fn is_capture(name: &Symbol) -> bool {
    name.as_str().strip_prefix("_cap").is_some_and(|rest| rest.is_empty() || rest.starts_with('_') || rest.bytes().all(|b| b.is_ascii_digit()))
}

/// String methods `SafeBuffer` keeps its mark through, escaping what they add.
fn keeps_mark(method: &str) -> bool {
    matches!(method, "+" | "<<" | "concat" | "safe_concat" | "prepend" | "%")
}

/// The framework helpers whose answer Rails marks safe.
fn answers_markup(method: &str) -> bool {
    crate::emit::ruby::is_view_helper_element(method)
        || crate::emit::ruby::is_view_helper_markup(method)
        || matches!(
            method,
            "h" | "escaped_or_nil" | "render" | "safe_join" | "capture" | "turbo_frame_tag" | "time_tag" | "button_tag" | "link_to_unless"
                | "link_to_unless_current" | "video_tag" | "audio_tag" | "picture_tag" | "favicon_link_tag" | "auto_discovery_link_tag"
                | "escape_once" | "html_escape_once" | "fields_for" | "form_for" | "fields" | "content_for" | "inline_svg_tag" | "image_submit_tag"
        )
}
