//! Classes a controller names from its path and the action being run: `"#{controller_path.camelize}::#{action_name.camelize}Presenter".constantize`.
//! For one run (a concrete controller and an action it answers) that is a known string, so a body is typed against the
//! join over the runs that reach it: `show` sees `ShowPresenter`, a helper `show` and `edit` both call sees the two.
//! The answers travel in `Ctx::ivar_bindings` under names no ivar can have, since that is what seeds a template too.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{Analyzer, parallel};
use crate::App;
use crate::analyze::body::{Ctx, union_many};
use crate::det::{HashMap, HashSet};
use crate::dialect::{Action, Controller, ControllerBodyItem, MethodReceiver};
use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal, OpAssignOp};
use crate::ident::{ClassId, Symbol};
use crate::naming;
use crate::span::Span;
use crate::ty::Ty;

/// Past this many classes a union says nothing a caller can use, and each send on it asks every one.
const MOST: usize = 256;
const DEPTH: usize = 12;

type Method = (ClassId, Symbol);

#[derive(Default)]
pub(crate) struct ActionNames {
    runs: Vec<Run>,
    /// The runs that reach each method, by the class (or concern) whose body holds it.
    reached_by: HashMap<Method, Vec<usize>>,
    /// What each of those bodies reads that depends on the run.
    reads: HashMap<Method, BTreeSet<Symbol>>,
    /// The reads of [`Self::reads`] joined over [`Self::reached_by`], for the pass being typed.
    joined: HashMap<Method, HashMap<Symbol, Ty>>,
    /// The run of each action, by its controller.
    run_of: HashMap<Method, usize>,
    /// The `helper_method`s some run answers, each with its [`call_key`].
    exposed: Vec<(Symbol, Symbol)>,
    /// Every name a run looks up, with the class it finds.
    pub(crate) names: BTreeMap<String, ClassId>,
}

struct Run {
    controller: ClassId,
    action: Symbol,
    routed: bool,
    /// What each name lookup answers in this run: `None` for a name that is no constant, where nothing catches the error.
    sites: HashMap<Symbol, Option<Ty>>,
    /// The methods whose value depends on a lookup, callees first, with the class each is defined in.
    dependents: Vec<Method>,
    /// Ivars only those methods write.
    memos: HashSet<Symbol>,
    readers: BTreeSet<Symbol>,
    /// `sites`, the dependents' values and the memos' types, for the pass being typed.
    answers: HashMap<Symbol, Ty>,
}

pub(crate) fn call_key(method: &Symbol) -> Symbol {
    Symbol::from(format!("{}()", method.as_str()))
}

pub(crate) fn is_call_key(key: &Symbol) -> bool {
    key.as_str().ends_with("()")
}

/// What a call of `method` on `self` answers in the runs `bindings` are for.
pub(crate) fn call_value(bindings: &HashMap<Symbol, Ty>, method: &Symbol) -> Option<Ty> {
    bindings.get(&call_key(method)).cloned()
}

/// The pseudo-ivar the name lookup at `span` is typed from. A concern's copies share it, and each has its own bindings.
pub(crate) fn site_key(span: Span) -> Symbol {
    Symbol::from(format!("{}:{}-{} constantize", span.file.0, span.start, span.end))
}

fn is_site_key(key: &Symbol) -> bool {
    key.as_str().ends_with(" constantize")
}

/// The lookup `expr` is, and whether a missing name answers nil.
pub(crate) fn lookup_site(expr: &Expr) -> Option<(&Expr, bool)> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else { return None };
    match (method.as_str(), args.as_slice()) {
        ("constantize", []) => Some((recv, false)),
        ("safe_constantize", []) => Some((recv, true)),
        _ => None,
    }
}

/// `body` does nothing that can raise but look a name up, and every run typed here finds it.
pub(crate) fn always_found(body: &Expr, bindings: &HashMap<Symbol, Ty>) -> bool {
    match &*body.node {
        ExprNode::Return { value } => always_found(value, bindings),
        ExprNode::Seq { exprs } => exprs.split_last().is_some_and(|(last, before)| {
            before.iter().all(|e| matches!(&*e.node, ExprNode::Assign { target: LValue::Var { .. }, value } if builds_text(value)))
                && always_found(last, bindings)
        }),
        _ => lookup_site(body).is_some() && bindings.get(&site_key(body.span)).is_some_and(|ty| !may_miss(ty)),
    }
}

fn builds_text(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::StringInterp { .. } | ExprNode::Lit { .. })
}

fn may_miss(ty: &Ty) -> bool {
    match ty {
        Ty::Bottom => true,
        Ty::Union { variants } => variants.contains(&Ty::Bottom),
        _ => false,
    }
}

/// What a lookup bound to `ty` answers: a run that misses raises, so it adds no value beside the classes the others find.
pub(crate) fn lookup_value(ty: &Ty) -> Ty {
    match ty {
        Ty::Union { variants } => {
            let mut found: Vec<Ty> = variants.iter().filter(|v| **v != Ty::Bottom).cloned().collect();
            if found.len() == 1 { found.remove(0) } else { Ty::Union { variants: found.into() } }
        }
        other => other.clone(),
    }
}

fn catches_name_error(rescues: &[crate::expr::RescueClause]) -> bool {
    rescues.iter().any(|rc| {
        rc.classes.is_empty()
            || rc.classes.iter().any(|c| matches!(&*c.node, ExprNode::Const { path }
                if path.last().is_some_and(|n| matches!(n.as_str(), "NameError" | "StandardError" | "Exception"))))
    })
}

struct Class<'a> {
    parent: Option<&'a ClassId>,
    /// By source order: a later `def` of the name replaces an earlier one.
    methods: HashMap<&'a Symbol, &'a Action>,
    public: Vec<&'a Symbol>,
    class_methods: HashSet<&'a str>,
    items: Vec<&'a ControllerBodyItem>,
}

struct Constants<'a> {
    classes: HashSet<&'a str>,
    above: HashMap<&'a str, Vec<&'a str>>,
    /// Names that hold something else: a constant's value, or a class only a gem or the framework has.
    others: HashSet<String>,
}

enum Found {
    Class(ClassId),
    Nothing,
    /// A constant this pass cannot name the value of.
    Other,
}

impl<'a> Constants<'a> {
    fn of(app: &'a App, known: impl Iterator<Item = &'a ClassId>) -> Self {
        let mut classes: HashSet<&str> = HashSet::default();
        let mut above: HashMap<&str, Vec<&str>> = HashMap::default();
        let mut others: HashSet<String> = HashSet::default();
        for m in &app.models {
            classes.insert(m.name.0.as_str());
            above.entry(m.name.0.as_str()).or_default().extend(m.parent.iter().map(|p| p.0.as_str()));
            others.extend(super::extract_const_assignments(&m.body).keys().map(|n| format!("{}::{}", m.name.0.as_str(), n.as_str())));
        }
        for c in &app.controllers {
            classes.insert(c.name.0.as_str());
            above.entry(c.name.0.as_str()).or_default().extend(c.parent.iter().map(|p| p.0.as_str()));
            others.extend(super::extract_controller_const_assignments(&c.body).keys().map(|n| format!("{}::{}", c.name.0.as_str(), n.as_str())));
        }
        for lc in &app.library_classes {
            others.extend(lc.constants_by_full_name().map(|(name, _)| name));
            if lc.origin.is_none() {
                classes.insert(lc.name.0.as_str());
                above.entry(lc.name.0.as_str()).or_default().extend(lc.parent.iter().chain(lc.includes()).map(|p| p.0.as_str()));
            }
        }
        others.extend(known.map(|id| id.0.as_str().to_string()).filter(|n| !classes.contains(n.as_str())));
        Self { classes, above, others }
    }

    /// A class or module of the app, one only its directory or its nested classes declare included.
    fn holds(&self, namespace: &str) -> bool {
        self.classes.iter().any(|c| c.strip_prefix(namespace).is_some_and(|rest| rest.is_empty() || rest.starts_with("::")))
    }

    /// `Object.const_get(name)`: each segment after the first is looked up in the class before it and what that inherits.
    fn find(&self, name: &str) -> Found {
        let name = name.strip_prefix("::").unwrap_or(name);
        let valid = name.split("::").all(|s| {
            s.starts_with(|c: char| c.is_ascii_uppercase()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        if !valid {
            // Not a name past ASCII: Ruby allows one, and nothing here reads its case.
            return if name.is_ascii() { Found::Nothing } else { Found::Other };
        }
        self.find_in(name, 0)
    }

    fn find_in(&self, name: &str, depth: usize) -> Found {
        if self.others.contains(name) || depth > DEPTH {
            return Found::Other;
        }
        if self.classes.contains(name) {
            return Found::Class(ClassId(Symbol::from(name)));
        }
        let Some((namespace, last)) = name.rsplit_once("::") else { return Found::Nothing };
        let holder = match self.find_in(namespace, depth + 1) {
            Found::Class(id) => id,
            Found::Nothing => return Found::Nothing,
            Found::Other => return Found::Other,
        };
        let mut pending: VecDeque<&str> = self.above.get(holder.0.as_str()).into_iter().flatten().copied().collect();
        let mut seen: HashSet<&str> = HashSet::default();
        while let Some(at) = pending.pop_front() {
            if !seen.insert(at) {
                continue;
            }
            let nested = format!("{at}::{last}");
            if self.others.contains(&nested) {
                return Found::Other;
            }
            if self.classes.contains(nested.as_str()) {
                return Found::Class(ClassId(Symbol::from(nested)));
            }
            pending.extend(self.above.get(at).into_iter().flatten().copied());
        }
        Found::Nothing
    }
}

/// One controller as a request sees it: every method it answers, with the class that defines it, nearest first.
struct Table<'a> {
    controller: &'a ClassId,
    methods: HashMap<&'a Symbol, Vec<(&'a ClassId, &'a Action)>>,
    /// `def self.controller_path` and the like, anywhere up the chain.
    class_methods: HashSet<&'a str>,
    items: Vec<&'a ControllerBodyItem>,
    public: BTreeSet<&'a Symbol>,
    /// `attr_reader :presenter`, which has no body to type.
    readers: BTreeSet<Symbol>,
    /// `attr_writer` / `attr_accessor`: anyone may write these.
    writers: BTreeSet<Symbol>,
    ivar_writers: HashMap<Symbol, usize>,
}

impl<'a> Table<'a> {
    fn method(&self, name: &Symbol) -> Option<(&'a ClassId, &'a Action)> {
        self.methods.get(name).and_then(|defs| defs.first()).copied()
    }
}

struct Fold<'t, 'a> {
    table: &'t Table<'a>,
    action: &'t str,
    /// Whether the path or the action had a part in it.
    from_run: std::cell::Cell<bool>,
}

impl Fold<'_, '_> {
    fn text(&self, e: &Expr, locals: &HashMap<Symbol, &Expr>, depth: usize) -> Option<String> {
        if depth > DEPTH {
            return None;
        }
        match &*e.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
            ExprNode::StringInterp { parts } => parts.iter().try_fold(String::new(), |mut out, part| {
                match part {
                    InterpPart::Text { value } => out.push_str(value),
                    InterpPart::Expr { expr } => out.push_str(&self.text(expr, locals, depth + 1)?),
                }
                Some(out)
            }),
            ExprNode::Var { name, .. } => self.text(locals.get(name)?, locals, depth + 1),
            // `@name ||= …`, where nothing else writes it.
            ExprNode::OpAssign { target: LValue::Ivar { name }, op: OpAssignOp::OrOr, value }
                if self.table.ivar_writers.get(name) == Some(&1) => self.text(value, locals, depth + 1),
            ExprNode::Send { recv, method, args, block: None, .. } => self.send(recv.as_ref(), method, args, locals, depth),
            _ => None,
        }
    }

    fn send(&self, recv: Option<&Expr>, method: &Symbol, args: &[Expr], locals: &HashMap<Symbol, &Expr>, depth: usize) -> Option<String> {
        let name = method.as_str();
        if recv.is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) {
            if !args.is_empty() {
                return None;
            }
            if recv.is_none() && let Some(value) = locals.get(method) {
                return self.text(value, locals, depth + 1);
            }
            if let Some((_, own)) = self.table.method(method) {
                return self.method(own, depth + 1);
            }
            return match name {
                "action_name" => self.action(),
                "controller_path" | "controller_name" => self.path(name),
                _ => None,
            };
        }
        let recv = recv?;
        // `params[:action]`, which the router sets over any query or form value.
        if is_bare(recv, "params") && self.table.method(&Symbol::from("params")).is_none() {
            let [key] = args else { return None };
            if !matches!(name, "[]" | "fetch") {
                return None;
            }
            let key = match &*key.node {
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                _ => return None,
            };
            return match key {
                "action" => self.action(),
                // The emitted program reads the class's own path for it.
                "controller" if self.table.method(&Symbol::from("controller_path")).is_none() => self.path("controller_path"),
                _ => None,
            };
        }
        if is_bare(recv, "class") && args.is_empty() {
            return match name {
                "controller_path" | "controller_name" => self.path(name),
                "name" | "to_s" if !self.table.class_methods.contains(name) => {
                    self.from_run.set(true);
                    Some(self.table.controller.0.as_str().to_string())
                }
                _ => None,
            };
        }
        let text = self.text(recv, locals, depth + 1)?;
        let args: Vec<String> = args.iter().map(|a| self.text(a, locals, depth + 1)).collect::<Option<_>>()?;
        transform(&text, name, &args.iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn action(&self) -> Option<String> {
        self.from_run.set(true);
        Some(self.action.to_string())
    }

    /// Not where the class gives its own: Rails' readers ask the class, and the router's string is not that answer.
    fn path(&self, reader: &str) -> Option<String> {
        if ["controller_path", "controller_name"].iter().any(|n| self.table.class_methods.contains(n)) {
            return None;
        }
        self.from_run.set(true);
        Some(if reader == "controller_name" { super::controller_name_of(self.table.controller) } else { super::controller_view_prefix(self.table.controller) })
    }

    fn method(&self, m: &Action, depth: usize) -> Option<String> {
        if !m.params.fields.is_empty() || !m.opt_params.is_empty() || !m.kw_params.is_empty() || m.rest_param.is_some() {
            return None;
        }
        let locals = straight_locals(&m.body);
        self.text(tail(&m.body)?, &locals, depth)
    }
}

fn is_bare(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Send { recv, method, args, block: None, .. }
        if method.as_str() == name && args.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)))
}

/// The one value a body answers, when it has no other way out.
fn tail(body: &Expr) -> Option<&Expr> {
    match &*body.node {
        ExprNode::Seq { exprs } => {
            let (last, before) = exprs.split_last()?;
            before.iter().all(|e| matches!(&*e.node, ExprNode::Assign { target: LValue::Var { .. }, .. })).then(|| tail(last))?
        }
        ExprNode::Return { value } => tail(value),
        _ => Some(body),
    }
}

/// The locals a body assigns once, before anything branches.
fn straight_locals(body: &Expr) -> HashMap<Symbol, &Expr> {
    fn count(e: &Expr, out: &mut HashMap<Symbol, usize>) {
        let mut note = |t: &LValue| if let LValue::Var { name, .. } = t { *out.entry(name.clone()).or_default() += 1 };
        match &*e.node {
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => note(target),
            ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(note),
            ExprNode::Lambda { params, .. } => params.iter().for_each(|p| *out.entry(p.clone()).or_default() += 1),
            _ => {}
        }
        e.node.for_each_child(&mut |c| count(c, out));
    }
    fn straight<'e>(e: &'e Expr, out: &mut HashMap<Symbol, &'e Expr>) {
        match &*e.node {
            ExprNode::Seq { exprs } => exprs.iter().for_each(|e| straight(e, out)),
            ExprNode::BeginRescue { body, .. } => straight(body, out),
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                out.insert(name.clone(), value);
            }
            _ => {}
        }
    }
    let mut found = HashMap::default();
    straight(body, &mut found);
    if !found.is_empty() {
        let mut writes = HashMap::default();
        count(body, &mut writes);
        found.retain(|name, _| writes.get(name) == Some(&1));
    }
    found
}

/// A String method's answer, only where Active Support, Ruby and the emitted runtime cannot differ on it.
fn transform(s: &str, method: &str, args: &[&str]) -> Option<String> {
    let snake = |s: &str| {
        s.split('/').all(|seg| {
            seg.split('_').all(|w| w.starts_with(|c: char| c.is_ascii_lowercase()) && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
        })
    };
    let camel = |s: &str| {
        s.split("::").all(|seg| seg.starts_with(|c: char| c.is_ascii_uppercase()) && seg.chars().all(|c| c.is_ascii_alphanumeric()))
    };
    let camelize = |s: &str| match () {
        _ if snake(s) => Some(naming::camelize_path(s)),
        _ if camel(s) => Some(s.to_string()),
        _ => None,
    };
    Some(match (method, args) {
        ("to_s" | "to_str" | "to_sym" | "freeze" | "dup" | "itself", []) => s.to_string(),
        ("camelize" | "camelcase", []) => camelize(s)?,
        ("classify", []) => camelize(&super::ivar_set::folded_singular(s)?)?,
        ("singularize", []) => super::ivar_set::folded_singular(s)?,
        ("pluralize", []) => {
            let many = naming::pluralize(s);
            (many == format!("{s}s") && super::ivar_set::folded_singular(&many).as_deref() == Some(s)).then_some(many)?
        }
        ("underscore", []) if snake(s) || camel(s) => naming::underscore(s),
        ("demodulize", []) => naming::demodulize(s).to_string(),
        ("deconstantize", []) => s.rsplit_once("::").map(|(head, _)| head.to_string()).unwrap_or_default(),
        ("capitalize", []) if s.is_ascii() => {
            let mut out = s.to_ascii_lowercase();
            if let Some(first) = out.get_mut(..1) { first.make_ascii_uppercase() }
            out
        }
        ("downcase", []) if s.is_ascii() => s.to_ascii_lowercase(),
        ("upcase", []) if s.is_ascii() => s.to_ascii_uppercase(),
        ("+" | "concat", [tail]) => format!("{s}{tail}"),
        ("delete_suffix", [t]) => s.strip_suffix(t).unwrap_or(s).to_string(),
        ("delete_prefix", [t]) => s.strip_prefix(t).unwrap_or(s).to_string(),
        ("remove", [t]) if !t.is_empty() => s.replace(t, ""),
        // A replacement's backslash is a back-reference.
        ("gsub", [from, to]) if !from.is_empty() && !to.contains('\\') => s.replace(from, to),
        ("sub", [from, to]) if !from.is_empty() && !to.contains('\\') => s.replacen(from, to, 1),
        // One plain character each: `tr` reads ranges, `^` and escapes in longer ones.
        ("tr", [from, to]) if from.len() == 1 && to.len() == 1 && ![*from, *to].contains(&"\\") => s.replace(from, to),
        _ => return None,
    })
}

/// The names a body calls on its own `self`, and whether it calls `super`.
fn mentions(e: &Expr, out: &mut BTreeSet<Symbol>, supers: &mut bool) {
    match &*e.node {
        ExprNode::Send { recv, method, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
            out.insert(method.clone());
        }
        ExprNode::MethodRef { name, .. } => {
            out.insert(name.clone());
        }
        ExprNode::Super { .. } => *supers = true,
        _ => {}
    }
    e.node.for_each_child(&mut |c| mentions(c, out, supers));
}

/// The symbols in a body, each with whether a call that runs the method it names takes it.
fn symbols(e: &Expr, sent: bool, out: &mut BTreeSet<(Symbol, bool)>) {
    if let ExprNode::Lit { value: Literal::Sym { value } } = &*e.node {
        out.insert((value.clone(), sent));
    }
    let sends = matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "send" | "__send__" | "public_send" | "method" | "try"));
    e.node.for_each_child(&mut |c| symbols(c, sends, out));
}

/// Each name lookup in a body, with whether the `NameError` of a missing name is caught where it is raised.
fn lookups<'e>(e: &'e Expr, guarded: bool, out: &mut Vec<(&'e Expr, bool)>) {
    if lookup_site(e).is_some() {
        out.push((e, guarded));
    }
    match &*e.node {
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            lookups(body, guarded || catches_name_error(rescues), out);
            rescues.iter().for_each(|rc| lookups(&rc.body, guarded, out));
            else_branch.iter().chain(ensure).for_each(|e| lookups(e, guarded, out));
        }
        ExprNode::RescueModifier { expr, fallback } => {
            lookups(expr, true, out);
            lookups(fallback, guarded, out);
        }
        _ => e.node.for_each_child(&mut |c| lookups(c, guarded, out)),
    }
}

fn ivar_writes(e: &Expr, f: &mut dyn FnMut(&Symbol, Option<&Expr>)) {
    match &*e.node {
        ExprNode::Assign { target: LValue::Ivar { name }, value } | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => f(name, Some(value)),
        ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(|t| if let LValue::Ivar { name } = t { f(name, None) }),
        _ => {}
    }
    e.node.for_each_child(&mut |c| ivar_writes(c, f));
}

fn depends(e: &Expr, calls: &HashSet<Symbol>, ivars: &HashSet<Symbol>, sites: &HashMap<Symbol, Option<Ty>>) -> bool {
    let here = match &*e.node {
        ExprNode::Send { recv, method, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => calls.contains(method),
        ExprNode::Ivar { name } => ivars.contains(name),
        _ => lookup_site(e).is_some() && sites.contains_key(&site_key(e.span)),
    };
    let mut found = here;
    e.node.for_each_child(&mut |c| found = found || depends(c, calls, ivars, sites));
    found
}

/// `Products.const_get(name)` as a `constantize`, only where each action's name reads the same: `const_get` also falls back to the top level.
pub(crate) fn const_gets_as_constantize(app: &mut App, known: &HashMap<ClassId, super::ClassInfo>, resolver: &super::ConstResolver) {
    fn sites<'e>(e: &'e Expr, out: &mut Vec<(&'e Expr, &'e Expr, &'e Expr)>) {
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node
            && method.as_str() == "const_get"
            && let ([name], ExprNode::Const { .. }) = (args.as_slice(), &*recv.node)
            && !matches!(&*name.node, ExprNode::Lit { .. })
        {
            out.push((e, recv, name));
        }
        e.node.for_each_child(&mut |c| sites(c, out));
    }
    let any = |c: &Controller| c.actions().any(|a| {
        let mut found = Vec::new();
        sites(&a.body, &mut found);
        !found.is_empty()
    });
    if !app.controllers.iter().any(any) {
        return;
    }
    let mut settled: HashMap<Span, Option<String>> = HashMap::default();
    {
        let app = &*app;
        let classes = classes(app);
        let constants = Constants::of(app, known.keys());
        for id in classes.keys() {
            let table = table(id, &classes);
            for (_, def) in table.methods.values().filter_map(|d| d.first()) {
                let mut found = Vec::new();
                sites(&def.body, &mut found);
                let locals = straight_locals(&def.body);
                for (site, recv, name) in found {
                    let ExprNode::Const { path } = &*recv.node else { continue };
                    let namespace = resolver.resolved_name(recv.span, path).map(str::to_string)
                        .unwrap_or_else(|| path.iter().map(Symbol::as_str).collect::<Vec<_>>().join("::"));
                    let namespace = namespace.trim_start_matches("::");
                    let agrees = |action: &Symbol| {
                        let fold = Fold { table: &table, action: action.as_str(), from_run: Default::default() };
                        let Some(text) = fold.text(name, &locals, 0).filter(|t| fold.from_run.get() && !t.starts_with("::")) else { return false };
                        if namespace == "Object" {
                            return !matches!(constants.find(&text), Found::Other);
                        }
                        match constants.find(&format!("{namespace}::{text}")) {
                            Found::Class(_) => true,
                            Found::Nothing => matches!(constants.find(&text), Found::Nothing),
                            Found::Other => false,
                        }
                    };
                    let prefix = (namespace == "Object" || constants.holds(namespace)) && table.public.iter().all(|a| agrees(a));
                    let answer = prefix.then(|| if namespace == "Object" { String::new() } else { format!("{namespace}::") });
                    let slot = settled.entry(site.span).or_insert_with(|| answer.clone());
                    if *slot != answer {
                        *slot = None;
                    }
                }
            }
        }
    }
    fn rewrite(e: &mut Expr, settled: &HashMap<Span, Option<String>>) {
        e.node.for_each_child_mut(&mut |c| rewrite(c, settled));
        let ExprNode::Send { recv: Some(recv), method, args, .. } = &mut *e.node else { return };
        let Some(Some(prefix)) = settled.get(&e.span) else { return };
        if method.as_str() != "const_get" || args.len() != 1 {
            return;
        }
        let name = args.remove(0);
        *method = Symbol::from("constantize");
        *recv = if prefix.is_empty() {
            name
        } else {
            let span = name.span;
            let mut parts = vec![InterpPart::Text { value: prefix.clone() }];
            match *name.node {
                ExprNode::StringInterp { parts: own } => parts.extend(own),
                _ => parts.push(InterpPart::Expr { expr: name }),
            }
            Expr::new(span, ExprNode::StringInterp { parts })
        };
    }
    if settled.values().any(Option::is_some) {
        let modules: HashSet<ClassId> = app.concern_spliced_actions.values().flat_map(|m| m.values().cloned()).collect();
        app.controllers.iter_mut().flat_map(|c| c.actions_mut()).for_each(|a| rewrite(&mut a.body, &settled));
        app.library_classes.iter_mut().filter(|lc| modules.contains(&lc.name)).flat_map(|lc| lc.methods_mut()).for_each(|m| rewrite(&mut m.body, &settled));
    }
}

impl ActionNames {
    pub(crate) fn of(app: &App, known: &HashMap<ClassId, super::ClassInfo>) -> Self {
        // Not every app's cost: with no lookup in a controller's methods there is nothing to ask.
        let looks_up = |c: &Controller| c.actions().any(|a| {
            let mut found = Vec::new();
            lookups(&a.body, false, &mut found);
            !found.is_empty()
        });
        if !app.controllers.iter().any(looks_up) {
            return Self::default();
        }
        let classes = classes(app);
        let constants = Constants::of(app, known.keys());
        let mut routes: BTreeMap<&str, BTreeSet<Symbol>> = BTreeMap::new();
        let flat = crate::lower::routes::flatten_routes_reachable(app);
        for r in &flat {
            routes.entry(r.controller.0.as_str()).or_default().insert(r.action.clone());
        }
        let mut names = Self::default();
        let mut ids: Vec<&ClassId> = classes.keys().copied().collect();
        ids.sort();
        for id in ids {
            let table = table(id, &classes);
            let looks_up = table.methods.values().filter_map(|d| d.first()).any(|(_, a)| {
                let mut found = Vec::new();
                lookups(&a.body, false, &mut found);
                !found.is_empty()
            });
            if looks_up {
                let routed = routes.get(id.0.as_str());
                names.add_controller(app, &table, routed, &constants);
            }
        }
        // A method a routed action reaches runs for those actions alone; one none reaches keeps what would run it.
        let reads = &names.reads;
        names.reached_by.retain(|method, _| reads.contains_key(method));
        for runs in names.reached_by.values_mut() {
            if runs.iter().any(|r| names.runs[*r].routed) {
                runs.retain(|r| names.runs[*r].routed);
            }
        }
        // A concern's own body is each includer's copy.
        let copies: Vec<(Method, Method)> = app.concern_spliced_actions.iter()
            .flat_map(|(controller, by_name)| by_name.iter().map(move |(name, module)| ((controller.clone(), name.clone()), (module.clone(), name.clone()))))
            .collect();
        let routed = |runs: &[Run], reached: &[usize]| reached.iter().any(|r| runs[*r].routed);
        for (copy, module) in &copies {
            let Some(reached) = names.reached_by.get(copy).cloned() else { continue };
            let reads = names.reads.get(copy).cloned().unwrap_or_default();
            let all = names.reached_by.entry(module.clone()).or_default();
            all.extend(reached);
            all.sort_unstable();
            all.dedup();
            names.reads.entry(module.clone()).or_default().extend(reads);
        }
        for (copy, module) in copies {
            let Some(all) = names.reached_by.get_mut(&module) else { continue };
            if !routed(&names.runs, all) {
                continue;
            }
            all.retain(|r| names.runs[*r].routed);
            // Not its own runs where no request reaches this includer's copy: it is the concern's body, which runs in the others.
            if !names.reached_by.get(&copy).is_some_and(|own| routed(&names.runs, own)) {
                let (all, reads) = (names.reached_by[&module].clone(), names.reads[&module].clone());
                names.reached_by.insert(copy.clone(), all);
                names.reads.insert(copy, reads);
            }
        }
        names
    }

    fn add_controller(&mut self, app: &App, table: &Table<'_>, routed: Option<&BTreeSet<Symbol>>, constants: &Constants<'_>) {
        // An action a template alone answers runs the filters too.
        let has_template = |action: &Symbol| {
            let stem = format!("{}/{}", super::controller_view_prefix(table.controller), action.as_str());
            app.views.iter().any(|v| v.name.as_str().strip_prefix(stem.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')))
        };
        let mut actions: Vec<(Symbol, bool)> = Vec::new();
        for action in routed.into_iter().flatten() {
            if table.public.contains(action) || table.methods.contains_key(&Symbol::from("action_missing")) || has_template(action) {
                actions.push((action.clone(), true));
            }
        }
        // Not left out where the route table is known to be incomplete: the action may be routed after all.
        let unsure = !app.routes.diagnostics.is_empty();
        actions.extend(table.public.iter().filter(|n| !routed.is_some_and(|r| r.contains(**n))).map(|n| ((*n).clone(), unsure)));

        // What a class body names (`helper_method`, `rescue_from with:`, a block filter), any of its actions can reach.
        let mut always: BTreeSet<Symbol> = BTreeSet::new();
        let mut named_there: BTreeSet<(Symbol, bool)> = BTreeSet::new();
        let mut filters = Vec::new();
        for item in &table.items {
            match item {
                ControllerBodyItem::Unknown { expr, .. } => {
                    mentions(expr, &mut always, &mut false);
                    symbols(expr, true, &mut named_there);
                }
                ControllerBodyItem::Filter { filter, .. } if !filter.kind.is_skip() => {
                    always.extend(filter.if_cond.iter().chain(&filter.unless_cond).cloned());
                    for e in filter.if_cond_expr.iter().chain(&filter.unless_cond_expr).chain(&filter.block) {
                        mentions(e, &mut always, &mut false);
                    }
                    filters.push(filter);
                }
                _ => {}
            }
        }
        always.extend(named_there.into_iter().map(|(n, _)| n));
        for (action, is_routed) in actions {
            let mut pending: VecDeque<(Symbol, usize)> = VecDeque::from([(action.clone(), 0)]);
            pending.extend(always.iter().map(|n| (n.clone(), 0)));
            pending.extend(filters.iter().filter(|f| super::before_filter_applies(f, &action)).map(|f| (f.target.clone(), 0)));
            let mut reached: BTreeSet<(Symbol, usize)> = BTreeSet::new();
            while let Some((name, at)) = pending.pop_front() {
                let Some((_, def)) = table.methods.get(&name).and_then(|defs| defs.get(at)) else { continue };
                if !reached.insert((name.clone(), at)) {
                    continue;
                }
                let mut calls = BTreeSet::new();
                let mut supers = false;
                mentions(&def.body, &mut calls, &mut supers);
                let mut named = BTreeSet::new();
                symbols(&def.body, false, &mut named);
                // Not an action a symbol names alone: `render :show` renders its template without running it.
                calls.extend(named.into_iter().filter(|(n, sent)| *sent || !table.public.contains(n)).map(|(n, _)| n));
                pending.extend(calls.into_iter().map(|n| (n, 0)));
                if supers {
                    pending.push_back((name, at + 1));
                }
            }
            let run = self.run(table, action, is_routed, constants);
            let index = self.runs.len();
            for (name, at) in reached {
                let (owner, def) = table.methods[&name][at];
                let key = (owner.clone(), name);
                let mut reads = BTreeSet::new();
                collect_reads(&def.body, &run, &mut reads);
                if !reads.is_empty() {
                    self.reads.entry(key.clone()).or_default().extend(reads);
                }
                // Even with nothing to read: a run this pass has no answer for has to spoil the join, not be left out of it.
                self.reached_by.entry(key).or_default().push(index);
            }
            self.run_of.insert((run.controller.clone(), run.action.clone()), index);
            self.runs.push(run);
        }
    }

    fn run(&mut self, table: &Table<'_>, action: Symbol, routed: bool, constants: &Constants<'_>) -> Run {
        let fold = Fold { table, action: action.as_str(), from_run: Default::default() };
        let mut sites: HashMap<Symbol, Option<Ty>> = HashMap::default();
        let mut defs: Vec<(&Symbol, &ClassId, &Action)> = table.methods.iter().filter_map(|(n, d)| d.first().map(|(o, a)| (*n, *o, *a))).collect();
        defs.sort_by_key(|(n, ..)| *n);
        for (_, _, def) in &defs {
            let mut found = Vec::new();
            lookups(&def.body, false, &mut found);
            if found.is_empty() {
                continue;
            }
            let locals = straight_locals(&def.body);
            for (site, guarded) in found {
                let Some((name, nil)) = lookup_site(site) else { continue };
                fold.from_run.set(false);
                let Some(text) = fold.text(name, &locals, 0).filter(|_| fold.from_run.get()) else { continue };
                let ty = match constants.find(&text) {
                    Found::Class(id) => {
                        self.names.insert(text.strip_prefix("::").unwrap_or(&text).to_string(), id.clone());
                        Some(Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![Ty::Class { id, args: vec![].into() }].into() })
                    }
                    Found::Nothing if nil => Some(Ty::Nil),
                    Found::Nothing => guarded.then_some(Ty::Bottom),
                    Found::Other => continue,
                };
                sites.insert(site_key(site.span), ty);
            }
        }
        let mut calls: HashSet<Symbol> = HashSet::default();
        let mut memos: HashSet<Symbol> = HashSet::default();
        loop {
            let before = (calls.len(), memos.len());
            for (name, _, def) in &defs {
                if !calls.contains(*name) && super::return_leaves(&def.body).iter().any(|leaf| depends(leaf, &calls, &memos, &sites)) {
                    calls.insert((*name).clone());
                }
            }
            let mut writes: HashMap<Symbol, bool> = HashMap::default();
            for (_, _, def) in &defs {
                ivar_writes(&def.body, &mut |name, value| {
                    let from_run = value.is_some_and(|v| depends(v, &calls, &memos, &sites));
                    *writes.entry(name.clone()).or_insert(true) &= from_run;
                });
            }
            memos.extend(writes.into_iter().filter(|(n, all)| *all && !table.writers.contains(n)).map(|(n, _)| n));
            calls.extend(table.readers.iter().filter(|n| memos.contains(*n)).cloned());
            if (calls.len(), memos.len()) == before {
                break;
            }
        }
        // A method that only fills a memo (`before_action :set_presenter`) is typed for what it writes.
        let mut dependents: Vec<Method> = Vec::new();
        let mut visited: HashSet<Symbol> = HashSet::default();
        let wanted: HashSet<&Symbol> = defs.iter().filter(|(name, _, def)| {
            let mut writes = false;
            ivar_writes(&def.body, &mut |n, _| writes |= memos.contains(n));
            writes || calls.contains(*name)
        }).map(|(n, ..)| *n).collect();
        let called: BTreeSet<Symbol> = {
            let mut out = BTreeSet::new();
            defs.iter().for_each(|(_, _, d)| mentions(&d.body, &mut out, &mut false));
            table.items.iter().for_each(|i| if let ControllerBodyItem::Unknown { expr, .. } = i {
                mentions(expr, &mut out, &mut false);
                let mut named = BTreeSet::new();
                symbols(expr, true, &mut named);
                out.extend(named.into_iter().map(|(n, _)| n));
            });
            out
        };
        for (name, _, def) in &defs {
            let mut writes = false;
            ivar_writes(&def.body, &mut |n, _| writes |= memos.contains(n));
            // Not an action nothing calls: its value is the response.
            if wanted.contains(name) && (writes || called.contains(*name)) {
                order(name, table, &wanted, &mut visited, &mut dependents);
            }
        }
        let readers = table.readers.iter().filter(|n| memos.contains(*n)).cloned().collect();
        Run { controller: table.controller.clone(), action, routed, sites, dependents, memos, readers, answers: HashMap::default() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }

    /// Lay the answers of the runs that reach `owner`'s `method` over `bindings`.
    pub(crate) fn bind(&self, bindings: &mut HashMap<Symbol, Ty>, owner: &ClassId, method: &Symbol) {
        if self.joined.is_empty() {
            return;
        }
        let Some(joined) = self.joined.get(&(owner.clone(), method.clone())) else { return };
        for (key, ty) in joined {
            lay(bindings, key, ty);
        }
    }

    /// [`Self::bind`] for a rendered template. `answer` is the controller's own, which a template others share joins in too.
    pub(crate) fn bind_view(&self, bindings: &mut HashMap<Symbol, Ty>, controller: &ClassId, action: &Symbol, answer: impl Fn(&Symbol) -> Option<Ty>) {
        if self.is_empty() {
            return;
        }
        let method = (controller.clone(), action.clone());
        let own = self.run_of.get(&method).map(std::slice::from_ref);
        let runs = own.or_else(|| self.reached_by.get(&method).map(Vec::as_slice)).unwrap_or_default();
        for (name, key) in &self.exposed {
            let ty = if runs.is_empty() { None } else { self.join(runs, key) };
            if let Some(ty) = ty.or_else(|| answer(name)) {
                lay(bindings, key, &ty);
            }
        }
        let Some(first) = runs.first() else { return };
        let memos: Vec<&Symbol> = self.runs[*first].memos.iter().filter(|k| bindings.contains_key(*k)).collect();
        for memo in memos {
            if let Some(ty) = self.join(runs, memo) {
                lay(bindings, memo, &ty);
            }
        }
    }

    /// What `method` answers over every run that has an answer, for a caller no run is known for.
    pub(crate) fn anywhere(&self, method: &Symbol) -> Option<Ty> {
        let key = call_key(method);
        let runs: Vec<usize> = (0..self.runs.len()).filter(|r| self.runs[*r].answers.contains_key(&key)).collect();
        if runs.is_empty() { None } else { self.join(&runs, &key) }
    }

    /// The join of one answer over `runs`: none where a run has none, and no more than a class (or a value) of the app's past [`MOST`].
    fn join(&self, runs: &[usize], key: &Symbol) -> Option<Ty> {
        let mut arms: Vec<Ty> = Vec::new();
        for r in runs {
            let run = &self.runs[*r];
            // A run that raises there adds no value to what the others find.
            if matches!(run.sites.get(key), Some(None)) {
                continue;
            }
            let ty = run.answers.get(key)?;
            let each: &[Ty] = match ty {
                Ty::Union { variants } => variants,
                one => std::slice::from_ref(one),
            };
            for t in each {
                if !arms.contains(t) {
                    arms.push(t.clone());
                }
            }
            if arms.len() > MOST {
                // Not left to the type it had: that is the `rescue` arm alone, and every class found would be refused on it.
                return Some(if is_site_key(key) { Ty::Union { variants: vec![Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![].into() }, Ty::Bottom].into() } } else { Ty::Untyped });
            }
        }
        // Every run raises there: the call is an unknown constant, as before.
        if arms.is_empty() {
            return None;
        }
        let missed = arms.contains(&Ty::Bottom);
        arms.retain(|t| *t != Ty::Bottom);
        if !missed {
            return Some(union_many(arms));
        }
        if arms.is_empty() {
            return Some(Ty::Bottom);
        }
        arms.push(Ty::Bottom);
        Some(Ty::Union { variants: arms.into() })
    }
}

/// An answer replaces a memo's controller-wide type, except for a nil the caller's own flow put there.
fn lay(bindings: &mut HashMap<Symbol, Ty>, key: &Symbol, ty: &Ty) {
    let nil = bindings.get(key).is_some_and(|had| matches!(had, Ty::Union { variants } if variants.contains(&Ty::Nil)));
    let ty = if nil { super::body::union_of(ty.clone(), Ty::Nil) } else { ty.clone() };
    bindings.insert(key.clone(), ty);
}

fn order(name: &Symbol, table: &Table<'_>, wanted: &HashSet<&Symbol>, visited: &mut HashSet<Symbol>, out: &mut Vec<Method>) {
    if !wanted.contains(name) || !visited.insert(name.clone()) {
        return;
    }
    let Some((owner, def)) = table.method(name) else { return };
    let mut calls = BTreeSet::new();
    mentions(&def.body, &mut calls, &mut false);
    for callee in &calls {
        order(callee, table, wanted, visited, out);
    }
    out.push((owner.clone(), name.clone()));
}

fn collect_reads(e: &Expr, run: &Run, out: &mut BTreeSet<Symbol>) {
    match &*e.node {
        ExprNode::Ivar { name } if run.memos.contains(name) => {
            out.insert(name.clone());
        }
        ExprNode::Send { recv, method, .. }
            if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) && (run.dependents.iter().any(|(_, n)| n == method) || run.readers.contains(method)) =>
        {
            out.insert(call_key(method));
        }
        _ => {
            if lookup_site(e).is_some() && run.sites.contains_key(&site_key(e.span)) {
                out.insert(site_key(e.span));
            }
        }
    }
    e.node.for_each_child(&mut |c| collect_reads(c, run, out));
}

fn classes(app: &App) -> HashMap<&ClassId, Class<'_>> {
    let mut out: HashMap<&ClassId, Class<'_>> = HashMap::default();
    for c in &app.controllers {
        let class = out.entry(&c.name).or_insert_with(|| Class { parent: None, methods: HashMap::default(), public: Vec::new(), class_methods: HashSet::default(), items: Vec::new() });
        class.parent = class.parent.or(c.parent.as_ref());
        let mut private = false;
        for item in &c.body {
            match item {
                ControllerBodyItem::PrivateMarker { .. } => private = true,
                ControllerBodyItem::Action { action, .. } => {
                    class.methods.insert(&action.name, action);
                    class.public.retain(|n| *n != &action.name);
                    if !private {
                        class.public.push(&action.name);
                    }
                }
                ControllerBodyItem::ClassMethod { method, .. } => {
                    if method.receiver == MethodReceiver::Class {
                        class.class_methods.insert(method.name.as_str());
                    }
                }
                _ => {}
            }
            class.items.push(item);
        }
    }
    out
}

fn table<'a>(id: &'a ClassId, classes: &HashMap<&'a ClassId, Class<'a>>) -> Table<'a> {
    let mut out = Table { controller: id, methods: HashMap::default(), class_methods: HashSet::default(), items: Vec::new(), public: BTreeSet::new(), readers: BTreeSet::new(), writers: BTreeSet::new(), ivar_writers: HashMap::default() };
    let mut seen: HashSet<&ClassId> = HashSet::default();
    let mut at = Some(id);
    while let Some((id, class)) = at.and_then(|id| classes.get_key_value(id)) {
        if !seen.insert(*id) {
            break;
        }
        for (name, action) in &class.methods {
            if !out.methods.contains_key(*name) && class.public.contains(name) {
                out.public.insert(*name);
            }
            out.methods.entry(*name).or_default().push((*id, *action));
            ivar_writes(&action.body, &mut |ivar, _| *out.ivar_writers.entry(ivar.clone()).or_default() += 1);
        }
        out.class_methods.extend(class.class_methods.iter());
        out.items.extend(class.items.iter());
        at = class.parent;
    }
    for item in &out.items {
        let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        let names = args.iter().filter_map(|a| if let ExprNode::Lit { value: Literal::Sym { value } } = &*a.node { Some(value.clone()) } else { None });
        match method.as_str() {
            "attr_reader" => out.readers.extend(names.filter(|n| !out.methods.contains_key(n))),
            "attr_writer" | "attr_accessor" => out.writers.extend(names),
            _ => {}
        }
    }
    out
}

impl Analyzer {
    /// Type each run's methods against this pass's registry; the classes whose bodies read an answer that moved.
    pub(super) fn type_action_names(&mut self, app: &App, constants: &super::body::ConstScope) -> HashSet<ClassId> {
        if self.action_names.is_empty() {
            return HashSet::default();
        }
        let mut names = std::mem::take(&mut self.action_names);
        {
            let this = &*self;
            let mut bodies: HashMap<&ClassId, Vec<&Controller>> = HashMap::default();
            for c in &app.controllers {
                bodies.entry(&c.name).or_default().push(c);
            }
            let find = |(owner, name): &Method| bodies.get(owner).into_iter().flatten().rev().find_map(|c| c.actions().filter(|a| a.name == *name).last());
            parallel::map(&mut names.runs, |run| {
                let mut answers: HashMap<Symbol, Ty> = run.sites.iter().filter_map(|(k, t)| Some((k.clone(), t.clone()?))).collect();
                // Twice: a method may read a memo a later one writes.
                for _ in 0..2 {
                    let mut written: HashMap<Symbol, Ty> = HashMap::default();
                    for method in &run.dependents {
                        let Some(action) = find(method) else { continue };
                        let mut ctx = Ctx {
                            self_ty: Some(Ty::Class { id: run.controller.clone(), args: vec![].into() }),
                            constants: constants.clone(),
                            ..Ctx::default()
                        };
                        let mut ivars = BTreeSet::new();
                        super::collect_ivar_reads(&action.body, &mut ivars);
                        // Another method's ivar is not this pass's to type.
                        ctx.ivar_bindings = ivars.into_iter().filter(|n| !run.memos.contains(n)).map(|n| (n, Ty::Untyped)).collect();
                        ctx.ivar_bindings.extend(answers.iter().map(|(k, t)| (k.clone(), t.clone())));
                        let ctx = this.seed_action_params(&ctx, &run.controller, None, &action.name, &action.params, &action.kw_params, action.block_param.as_ref(), action.rest_param.as_ref());
                        let mut body = action.body.clone();
                        this.body_typer().with_names_by_action(true).analyze_method_body(&mut body, &ctx);
                        let key = call_key(&action.name);
                        match super::tuple_return_ty(&body).or_else(|| super::effective_return_ty(&body)).filter(|t| !t.has_unknown_arm()) {
                            Some(ty) => answers.insert(key, ty),
                            None => answers.remove(&key),
                        };
                        let mut wrote = HashMap::default();
                        super::extract_ivar_assignments(&body, &mut wrote);
                        for (name, ty) in wrote.into_iter().filter(|(n, t)| run.memos.contains(n) && !t.has_unknown_arm()) {
                            let ty = match written.remove(&name) {
                                Some(had) => super::body::union_of(had, ty),
                                None => ty,
                            };
                            let value = ty.clone().strip_nil();
                            if run.readers.contains(&name) {
                                answers.insert(call_key(&name), value.clone());
                            }
                            answers.insert(name.clone(), value);
                            written.insert(name, ty);
                        }
                    }
                }
                run.answers = answers;
            });
        }
        names.exposed = app.view_visible_controller_methods.iter()
            .map(|name| (name.clone(), call_key(name)))
            .filter(|(_, key)| names.runs.iter().any(|r| r.answers.contains_key(key)))
            .collect();
        let before = std::mem::take(&mut names.joined);
        names.joined = names.reads.iter().filter_map(|(method, reads)| {
            let runs = names.reached_by.get(method)?;
            let joined: HashMap<Symbol, Ty> = reads.iter().filter_map(|key| Some((key.clone(), names.join(runs, key)?))).collect();
            (!joined.is_empty()).then(|| (method.clone(), joined))
        }).collect();
        let moved = names.reads.keys().filter(|m| before.get(*m) != names.joined.get(*m)).map(|(class, _)| class.clone()).collect();
        self.action_names = names;
        moved
    }

    /// The value `controller`'s own method of `name` was last read to answer.
    pub(super) fn controller_answer(&self, controller: &ClassId, name: &Symbol) -> Option<Ty> {
        let mut at = Some(controller);
        for _ in 0..32 {
            let class = self.classes.get(at?)?;
            if let Some(ty) = class.instance_methods.get(name) {
                return Some(match ty {
                    Ty::Fn(f) => (*f.ret).clone(),
                    other => other.clone(),
                });
            }
            at = class.parent.as_ref();
        }
        None
    }
}
