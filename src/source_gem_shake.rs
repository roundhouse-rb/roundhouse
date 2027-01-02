//! The part of a gem compiled from source (`ingest::auto_source_gems`)
//! that the program reaches, for the Spinel tree.
//!
//! Spinel compiles every class and method a tree carries, so a gem's code
//! the app never runs still has to compile there. parslet's `Context`
//! defines methods on each instance (`singleton_class.send(:define_method,
//! …)`), a shape spinel refuses, and lobsters never reaches it: only
//! `Transform#apply` builds one, and lobsters parses without transforming.
//!
//! Reached is decided on the analyzed IR, from the app's own code:
//!
//! - a class is reached when a reached body names it (a constant), or it
//!   is the parent, an included module or an enclosing namespace of a
//!   reached class, or a subclass of a reached class whose `inherited`
//!   hook hears of it as it loads, or a class that registers itself with
//!   a reached one (`Gems::registered_with`);
//! - a call reaches the method the receiver's class answers it with: the
//!   named class's class method for `Const.m`, the receiver's type for a
//!   typed receiver, and `self`'s class and its reached descendants for a
//!   receiverless call. A receiver of unknown type reaches the method of
//!   that name on every reached class, so a dispatch the analysis cannot
//!   pin keeps too much rather than too little; but a class nothing names
//!   (`Transform`) is not one of them.
//!
//! A gem class nothing reaches is left out; a reached one keeps its
//! reached methods, its accessors, and the methods Ruby calls without a
//! call site (`initialize`, `to_s`, `==`, …).
//!
//! Every rule only adds, so reach is their least fixpoint, and a worklist
//! gets there pairing each class with each call once: a call is answered
//! by the classes reached so far, and a class, once reached, answers the
//! calls made so far.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use crate::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{AccessorKind, LibraryClass, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::span::FileId;
use crate::ty::Ty;

/// Methods Ruby dispatches without a textual call site, and `process_action`, which the runtime's dispatch sends a
/// controller (a gem's `Controller.action(name)` endpoint reaches it there).
const IMPLICIT: &[&str] = &[
    "process_action", "initialize", "initialize_copy", "initialize_dup", "initialize_clone", "to_s", "to_str", "to_a", "to_ary",
    "to_h", "to_hash", "to_proc", "to_sym", "to_i", "to_int", "to_f", "inspect", "hash", "eql?", "==", "===",
    "<=>", "each", "call", "coerce", "method_missing", "respond_to_missing?", "inherited", "included",
    "extended", "prepended", "method_added", "freeze", "dup", "clone",
];

/// A call by a name built at run time; the prefix and the suffix the name has follow, split by `\u{1}`.
const DYNAMIC: &str = "\u{0}send ";
/// A call by the name a method's positional parameter holds: the method and the index follow.
const PARAM: &str = "\u{0}param ";
/// What a call site passes as a positional argument of a method a [`PARAM`] is of: the method, the index (`*` for every one) and the [`Name::encode`]d argument follow.
const ARG: &str = "\u{0}arg ";
/// A call of the method that follows that passes a block (`*`: of a name not known), `Class\u{1}name` when its
/// receiver is of a known class.
const BLOCK: &str = "\u{0}block ";
/// A call that passes on the block its enclosing method was given (`add(label, &block)` in `def update(label, &block)`):
/// the forwarder's `Class\u{1}method`, `\u{2}`, and what a [`BLOCK`] of the call would name follow. It passes a block
/// only if one may reach the forwarder ([`blocks_passed`]).
const FORWARD: &str = "\u{0}forward ";

/// What a name built at run time is known to be.
#[derive(Clone, PartialEq, Debug)]
enum Name {
    Exact(String),
    Built(String, String),
}

impl Name {
    fn encode(&self) -> String {
        match self {
            Name::Exact(n) => format!("={n}"),
            Name::Built(prefix, suffix) => format!("~{prefix}\u{1}{suffix}"),
        }
    }

    fn call(&self, target: &Target) -> Call {
        match self {
            Name::Exact(n) => (Target::Any, n.clone()),
            Name::Built(prefix, suffix) => (target.clone(), format!("{DYNAMIC}{prefix}\u{1}{suffix}")),
        }
    }
}

/// The call an [`ARG`]'s encoded argument makes from a send on `target`.
fn passed_call(target: &Target, encoded: &str) -> Call {
    if let Some(n) = encoded.strip_prefix('=') {
        return Name::Exact(n.to_string()).call(target);
    }
    match encoded.strip_prefix('~').and_then(|b| b.split_once('\u{1}')) {
        Some((prefix, suffix)) => Name::Built(prefix.to_string(), suffix.to_string()).call(target),
        None => (target.clone(), format!("{DYNAMIC}\u{1}")),
    }
}

fn built_matches(name: &str, pattern: &str) -> bool {
    let (prefix, suffix) = pattern.split_once('\u{1}').unwrap_or(("", pattern));
    name.len() >= prefix.len() + suffix.len() && name.starts_with(prefix) && name.ends_with(suffix)
}

/// `(method, index)` of a [`PARAM`] or [`ARG`] call, and an [`ARG`]'s encoded argument.
fn passed_key(rest: &str) -> Option<(&str, &str, &str)> {
    let mut parts = rest.splitn(3, '\u{1}');
    Some((parts.next()?, parts.next()?, parts.next().unwrap_or("")))
}

/// What `calls` call once each [`PARAM`] is paired with the [`ARG`]s its method is called with.
fn pair_passed(calls: &[Call]) -> Vec<Call> {
    let mut passed: HashMap<(&str, &str), Vec<&str>> = HashMap::default();
    for (_, method) in calls {
        if let Some((m, i, encoded)) = method.strip_prefix(ARG).and_then(passed_key) {
            passed.entry((m, i)).or_default().push(encoded);
        }
    }
    let mut out = Vec::new();
    for (target, method) in calls {
        if method.starts_with(ARG) {
            continue;
        }
        let Some((m, i, _)) = method.strip_prefix(PARAM).and_then(passed_key) else {
            out.push((target.clone(), method.clone()));
            continue;
        };
        for encoded in passed.get(&(m, i)).into_iter().chain(passed.get(&(m, "*"))).flatten() {
            out.push(passed_call(target, encoded));
        }
    }
    out
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Target {
    /// A receiver of unknown type.
    Any,
    /// `self`'s or a typed receiver's class (and its reached descendants);
    /// `true` for the class side.
    Virtual(String, bool),
    /// `super` from a method of this class.
    Super(String, bool),
    /// `self` in a body of the app's own (a root, its class not known here): of the gem
    /// classes, only those an app class mixes in or inherits ([`Gems::app_mixins`]) answer.
    AppSelf,
}

type MethodKey = (String, bool, String);
type Call = (Target, String);
type Const = (Option<String>, String);

/// `.name` and `.name =` in Ruby source.
fn called_names(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'.' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_lowercase() || *b == b'_') {
            let start = i + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') {
                end += 1;
            }
            if bytes.get(end).is_some_and(|b| *b == b'?' || *b == b'!') {
                end += 1;
            }
            let name = &source[start..end];
            let rest = source[end..].trim_start();
            if rest.starts_with('=') && !rest.starts_with("==") && !rest.starts_with("=~") && !rest.starts_with("=>") {
                out.push(format!("{name}="));
            }
            out.push(name.to_string());
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

pub(crate) fn shake(app: &App) -> Option<App> {
    let gems = Gems::of(app)?;
    let reached = gems.reach(app);
    let mut trimmed = gems.trim(app, &reached);
    // Nor a gem's controller no route dispatches to (`unreachable_views::unrouted_gem_controllers`).
    let unrouted = crate::ingest::unreachable_views::unrouted_gem_controllers(app);
    if app.controllers.iter().any(|c| unrouted.contains(c.name.0.as_str())) {
        trimmed.get_or_insert_with(|| app.clone()).controllers.retain(|c| !unrouted.contains(c.name.0.as_str()));
    }
    trimmed
}

/// An error in a gem's code the program does not reach becomes a note: the Spinel tree leaves that
/// code out (`shake`), and the ruby family runs the installed gem, so no emitted program holds it.
pub fn demote_unreached_gem_errors(app: &App, diags: &mut [crate::diagnostic::Diagnostic]) {
    if !diags.iter().any(|d| d.severity == crate::diagnostic::Severity::Error) {
        return;
    }
    if let Some(unreached) = UnreachedGemCode::of(app) {
        unreached.demote(diags);
    }
}

/// The gem code an app does not reach, read once so the demotion can follow a step that rewrites
/// the app's bodies (an in-place `constantize` lowering drops a name a gem class is reached by).
pub struct UnreachedGemCode(Vec<crate::span::Span>);

impl UnreachedGemCode {
    pub fn of(app: &App) -> Option<Self> {
        let gems = Gems::of(app)?;
        let reached = gems.reach(app);
        let mut unreached: Vec<crate::span::Span> = Vec::new();
        for c in app.library_classes.iter().filter(|c| gems.is_gem(c)) {
            let owner = c.name.0.as_str();
            let class_reached = reached.classes.contains(owner);
            for m in c.methods() {
                let kept = class_reached
                    && m.body.decisions & crate::expr::UNCALLED_DEFINER == 0
                    && (matches!(m.kind, AccessorKind::AttributeReader | AccessorKind::AttributeWriter)
                        || IMPLICIT.contains(&m.name.as_str())
                        || reached.methods.contains(&(owner.to_string(), m.receiver == MethodReceiver::Class, m.name.to_string())));
                if !kept && m.body.span.file.0 != 0 {
                    unreached.push(m.body.span);
                } else if !reached.may_pass_block(&gems, owner, m.name.as_str()) {
                    block_given_branches(&m.body, &mut unreached);
                }
            }
            if !class_reached {
                unreached.extend(c.include_spans().copied().filter(|s| s.file.0 != 0));
                unreached.extend(c.constants().map(|(_, v)| v.span).filter(|s| s.file.0 != 0));
            }
        }
        unreached.extend(app.views.iter().filter(|v| gems.unreached_action_view(v.name.as_str(), &reached)).map(|v| v.body.span).filter(|s| s.file.0 != 0));
        // Not only library classes: a gem's controller no route dispatches to runs no action either.
        let unrouted = crate::ingest::unreachable_views::unrouted_gem_controllers(app);
        for c in app.controllers.iter().filter(|c| unrouted.contains(c.name.0.as_str())) {
            unreached.extend(c.actions().map(|a| a.body.span).chain(c.class_methods().map(|m| m.body.span)).filter(|s| s.file.0 != 0));
        }
        Some(UnreachedGemCode(unreached))
    }

    /// Whether `span` lies in gem code the app does not reach.
    pub fn covers(&self, span: &crate::span::Span) -> bool {
        span.file.0 != 0 && self.0.iter().any(|u| u.file == span.file && u.start <= span.start && span.end <= u.end)
    }

    /// [`demote_unreached_gem_errors`] over this code.
    pub fn demote(&self, diags: &mut [crate::diagnostic::Diagnostic]) {
        use crate::diagnostic::Severity;
        for d in diags.iter_mut().filter(|d| d.severity == Severity::Error && self.covers(&d.span)) {
            d.severity = Severity::Info;
            d.message.push_str(" (in a gem's code the app does not reach: the Spinel tree leaves it out)");
        }
    }
}

/// What the program reaches: classes by name, methods by owner, side and name.
#[derive(Debug, PartialEq, Eq)]
struct Reached {
    classes: HashSet<String>,
    methods: HashSet<MethodKey>,
    /// The method names a reached call passes a block to ([`BLOCK`], and a [`FORWARD`] whose forwarder may be given one).
    blocks: HashSet<String>,
}

impl Reached {
    /// Whether a reached call may pass `owner`'s `method` a block.
    fn may_pass_block(&self, gems: &Gems<'_>, owner: &str, method: &str) -> bool {
        passes_block(&self.blocks, gems, owner, method)
    }
}

fn passes_block(blocks: &HashSet<String>, gems: &Gems<'_>, owner: &str, method: &str) -> bool {
    // `Pool.new(size: 2) { … }` runs `initialize` with that block.
    let named = |called: &str| called == method || called == "*" || (called == "new" && method == "initialize");
    blocks.iter().any(|b| match b.split_once('\u{1}') {
        Some((c, m)) => named(m) && (gems.ancestors(c).iter().any(|a| a == owner) || gems.ancestors(owner).iter().any(|a| a == c)),
        None => named(b),
    })
}

/// What the reached calls pass a block to: each [`BLOCK`], and each [`FORWARD`] whose forwarder some call, itself
/// perhaps a forward, may pass a block. Ruby's `update(label, &block)` hands `add` a block only if its caller gave one.
fn blocks_passed<'c>(gems: &Gems<'_>, calls: impl IntoIterator<Item = &'c Call>) -> HashSet<String> {
    let mut blocks = HashSet::default();
    let mut forwards = Vec::new();
    for (_, m) in calls {
        if let Some(b) = m.strip_prefix(BLOCK) {
            blocks.insert(b.to_string());
        } else if let Some((from, to)) = m.strip_prefix(FORWARD).and_then(|f| f.split_once('\u{2}'))
            && let Some((owner, method)) = from.split_once('\u{1}')
        {
            forwards.push((owner, method, to));
        }
    }
    loop {
        let before = forwards.len();
        forwards.retain(|(owner, method, to)| {
            let passed = passes_block(&blocks, gems, owner, method);
            if passed {
                blocks.insert(to.to_string());
            }
            !passed
        });
        if forwards.len() == before {
            return blocks;
        }
    }
}

/// The then-branches of `x if block_given?` in a body no call passes a block to.
fn block_given_branches(body: &Expr, out: &mut Vec<crate::span::Span>) {
    if let ExprNode::If { cond, then_branch, .. } = &*body.node
        && is_block_given(cond)
    {
        out.push(then_branch.span);
    }
    body.node.for_each_child(&mut |c| block_given_branches(c, out));
}

fn is_block_given(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "block_given?" && args.is_empty())
}

/// `x if block_given?` as its else-branch, in a body no call passes a block to.
fn drop_block_given(e: &mut Expr) {
    e.node.for_each_child_mut(&mut drop_block_given);
    if let ExprNode::If { cond, else_branch, .. } = &*e.node
        && is_block_given(cond)
    {
        *e = else_branch.clone();
    }
}

/// `ruby2_keywords(:set_slot)` and its kin lose the names trim left out, and go when none is left: Ruby raises
/// NameError on a name its class does not define. Not a name the class never defined (`private_class_method :new`
/// names an inherited method).
fn keeps_a_named_method(call: &mut Expr, dropped: &HashSet<(bool, String)>) -> bool {
    let ExprNode::Send { recv: None, method, args, .. } = &mut *call.node else { return true };
    let class_side = match method.as_str() {
        "ruby2_keywords" | "private" | "protected" | "public" | "module_function" => false,
        "private_class_method" | "public_class_method" => true,
        _ => return true,
    };
    let gone = |a: &Expr| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if dropped.contains(&(class_side, value.to_string())));
    if args.is_empty() || !args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { .. } })) {
        return true;
    }
    args.retain(|a| !gone(a));
    !args.is_empty()
}

fn mounted(app: &App, file: FileId) -> bool {
    let Some(lock) = app.gem_lock.as_ref() else { return false };
    app.source_path(file).is_some_and(|path| {
        app.auto_source_gems
            .iter()
            .any(|gem| lock.version_of(gem).is_some_and(|v| crate::ingest::source_gems::file_of(path, gem, v)))
    })
}

/// The classes a gem compiled from its source writes.
pub(crate) fn classes_from_source(app: &App) -> crate::det::HashSet<crate::ident::ClassId> {
    if app.auto_source_gems.is_empty() {
        return Default::default();
    }
    app.library_classes.iter().filter(|c| file_of_class(c).is_some_and(|f| mounted(app, f))).map(|c| c.name.clone()).collect()
}

/// The file `c` is written in: a class records no span of its own, so the first real file among its parts says.
pub(crate) fn file_of_class(c: &LibraryClass) -> Option<FileId> {
    // The class's own header first: a macro the gem defines (parslet's `rule`) leaves its expanded methods' spans in the gem.
    std::iter::once(c.parent_span.file)
        .chain(c.include_spans().map(|span| span.file))
        // An `include` a pass dropped is still listed. Ahead of the methods, which a gem's hook may have copied in.
        // Not a call: a class a gem only reopens to `prepend` to (devise's `RouteSet`) is Rails' to call, which the shake does not see.
        .chain(c.ran.own_spans().map(|span| span.file))
        .chain(c.constants().map(|(_, value)| value.span.file))
        .chain(c.methods().map(|m| m.body.span.file))
        .find(|file| file.0 != 0)
}

/// The gems' classes and the class graph reach walks; none of it changes as reach grows.
struct Gems<'a> {
    names: HashSet<String>,
    /// Every constant the program writes, as written: a module only these name is a value no call of unknown receiver holds.
    written_consts: HashSet<String>,
    entries: HashMap<String, Vec<&'a LibraryClass>>,
    /// `(owner, class side, method)` for every method a class defines.
    defined: HashSet<(&'a str, bool, &'a str)>,
    /// The classes defining a method of this name, on either side.
    owners: HashMap<&'a str, Vec<&'a str>>,
    /// The methods some definition of which calls by a name it is passed (`send(notification, …)`).
    sinks: HashSet<&'a str>,
    /// The gem classes an app class includes, extends or inherits, and their ancestors.
    app_mixins: HashSet<String>,
    /// The models and controllers, which are no library class: their parent and what they mix in, as written.
    app_classes: HashMap<String, (Option<String>, Vec<String>)>,
    /// The gem classes whose file requires a gem the app does not have (orm_adapter's `data_mapper.rb`:
    /// `require 'dm-core'`): Ruby raises LoadError there, so they never exist.
    unloadable: HashSet<String>,
    /// A model's methods copied from a gem module, by `(model, class side, name)`: walked as the model's own when a
    /// call reaches it, which no root does for a body whose spans are the gem's.
    model_copies: HashMap<(String, bool, String), Vec<&'a crate::dialect::MethodDef>>,
    /// Lazily collected constant leaf names mutated anywhere in the gem AST (`NAMES << :x`, local/ivar aliases).
    mutated_consts: OnceCell<HashSet<String>>,
    /// Indexed ivar assignments across all gem entries, grouped by ivar name.
    ivar_writes_by_name: HashMap<&'a str, Vec<(&'a str, bool, &'a Expr)>>,
    /// Indexed constant initializer expressions across all gem entries, grouped by constant leaf name.
    const_values_by_leaf: HashMap<&'a str, Vec<&'a Expr>>,
    /// Memoized method resolution orders keyed by `(class_name, class_side)`.
    ancestors_cache: RefCell<HashMap<(String, bool), Rc<[String]>>>,
}

/// `super` from `owner`'s method: the definition after `owner` in a lookup order (for a module a class prepends, the
/// class's own).
fn next_definition(lineage: &[String], module: &str, defines: impl Fn(&str) -> bool) -> Option<String> {
    let at = lineage.iter().position(|a| a == module)?;
    lineage[at + 1..].iter().find(|a| defines(a)).cloned()
}

impl<'a> Gems<'a> {
    fn is_validator_class(&self, class: &str) -> bool {
        let mut cur = class.trim_start_matches("::").to_string();
        let mut seen: HashSet<String> = HashSet::default();
        for _ in 0..32 {
            if !seen.insert(cur.clone()) {
                return false;
            }
            let parent = self
                .entries
                .get(cur.as_str())
                .and_then(|es| es.iter().find_map(|c| c.parent.as_ref().map(|p| p.0.as_str().to_string())))
                .or_else(|| self.app_classes.get(cur.as_str()).and_then(|(p, _)| p.clone()));
            let Some(next) = parent else { return false };
            let trimmed = next.trim_start_matches("::");
            if matches!(trimmed, "ActiveModel::Validator" | "ActiveModel::EachValidator") {
                return true;
            }
            cur = self
                .resolve(Some(cur.as_str()), next.as_str())
                .unwrap_or_else(|| trimmed.to_string());
        }
        false
    }

    fn is_module(&self, name: &str) -> bool {
        self.entries.get(name).is_some_and(|e| e.iter().any(|c| c.is_module))
    }

    fn of(app: &'a App) -> Option<Self> {
        if app.auto_source_gems.is_empty() {
            return None;
        }
        app.gem_lock.as_ref()?;
        let mut names: HashSet<String> = app
            .library_classes
            .iter()
            .filter(|c| file_of_class(c).is_some_and(|file| mounted(app, file)))
            .map(|c| c.name.0.to_string())
            .collect();
        if names.is_empty() {
            return None;
        }
        // Not the app's: a partless reopening (`class Expression` only enclosing `Treetop`) has no file, but its name is the gem's.
        let partless: Vec<String> = app
            .library_classes
            .iter()
            .filter(|c| file_of_class(c).is_none())
            .map(|c| c.name.0.to_string())
            .filter(|n| names.contains(n) || names.iter().any(|g| g.starts_with(&format!("{n}::")) || n.starts_with(&format!("{g}::"))))
            .collect();
        names.extend(partless);
        let mut entries: HashMap<String, Vec<&LibraryClass>> = HashMap::default();
        let mut defined = HashSet::default();
        let mut owners: HashMap<&str, Vec<&str>> = HashMap::default();
        let mut owner_seen: HashSet<(&str, &str)> = HashSet::default();
        for c in &app.library_classes {
            entries.entry(c.name.0.to_string()).or_default().push(c);
            for m in c.methods() {
                if defined.insert((c.name.0.as_str(), m.receiver == MethodReceiver::Class, m.name.as_str()))
                    && owner_seen.insert((m.name.as_str(), c.name.0.as_str()))
                {
                    owners.entry(m.name.as_str()).or_default().push(c.name.0.as_str());
                }
            }
        }
        let mut sinks = HashSet::default();
        for c in &app.library_classes {
            for m in c.methods().filter(|m| !m.params.is_empty()) {
                if sends_by_parameter(&m.body, &m.params) {
                    sinks.insert(m.name.as_str());
                }
            }
        }
        let app_classes = Self::app_classes_of(app);
        let unloadable = unloadable_classes(app, &names);
        let mut model_copies: HashMap<(String, bool, String), Vec<&'a crate::dialect::MethodDef>> = HashMap::default();
        for model in &app.models {
            for m in model.methods().filter(|m| !m.body.span.is_synthetic() && mounted(app, m.body.span.file)) {
                model_copies.entry((model.name.0.to_string(), m.receiver == MethodReceiver::Class, m.name.to_string())).or_default().push(m);
            }
        }
        let mut written_consts: HashSet<String> = HashSet::default();
        fn consts_in(e: &crate::expr::Expr, out: &mut HashSet<String>) {
            match &*e.node {
                ExprNode::Const { path } => {
                    out.insert(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::"));
                }
                // A module named by a string (`"::Doorkeeper::SecretStoring::Sha256Hash"`), or one a string built on its
                // namespace may name, is a value its class methods are called on, as a written one is.
                ExprNode::Lit { value: Literal::Str { value } }
                    if value.trim_start_matches("::").starts_with(|c: char| c.is_ascii_uppercase())
                        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == ':' || c == '_') =>
                {
                    out.insert(value.trim_start_matches("::").to_string());
                }
                ExprNode::StringInterp { parts }
                    if let Some(crate::expr::InterpPart::Text { value }) = parts.first()
                        && let Some(namespace) = value.trim_start_matches("::").strip_suffix("::") =>
                {
                    out.insert(format!("{namespace}::*"));
                }
                _ => {}
            }
            e.node.for_each_child(&mut |c| consts_in(c, out));
        }
        for c in &app.library_classes {
            for e in c.methods().map(|m| &m.body).chain(c.calls()).chain(c.constants().map(|(_, v)| v)).chain(c.ran.variables()) {
                consts_in(e, &mut written_consts);
            }
        }
        crate::lower::for_each_emit_body_ref(app, &mut |e| consts_in(e, &mut written_consts));
        let built: Vec<String> = written_consts.iter().filter_map(|w| w.strip_suffix("::*").map(str::to_string)).collect();
        written_consts.retain(|w| !w.ends_with("::*"));
        for namespace in built {
            let prefix = format!("{namespace}::");
            written_consts.extend(entries.keys().filter(|k| k.strip_prefix(prefix.as_str()).is_some_and(|rest| !rest.contains("::")) && !unloadable.contains(k.as_str())).map(|k| k.to_string()));
        }
        let ivar_writes_by_name = Self::collect_ivar_writes(&entries);
        let mut const_values_by_leaf: HashMap<&'a str, Vec<&'a Expr>> = HashMap::default();
        for entry in entries.values().flatten() {
            for (name, value) in entry.constants() {
                const_values_by_leaf.entry(name.as_str()).or_default().push(value);
            }
        }
        let mut gems = Gems {
            names,
            written_consts,
            entries,
            defined,
            owners,
            sinks,
            app_mixins: HashSet::default(),
            app_classes,
            unloadable,
            model_copies,
            mutated_consts: OnceCell::new(),
            ivar_writes_by_name,
            const_values_by_leaf,
            ancestors_cache: RefCell::new(HashMap::default()),
        };
        gems.app_mixins = gems.mixed_into_the_app(app);
        Some(gems)
    }

    /// Each model's and controller's parent and the modules it mixes in (a model macro's too), as written.
    fn app_classes_of(app: &App) -> HashMap<String, (Option<String>, Vec<String>)> {
        let mut out: HashMap<String, (Option<String>, Vec<String>)> = HashMap::default();
        for m in &app.models {
            let entry = out.entry(m.name.0.to_string()).or_default();
            entry.0 = m.parent.as_ref().map(|p| p.0.to_string());
            for item in &m.body {
                if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item
                    && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                    && matches!(method.as_str(), "include" | "extend" | "prepend")
                {
                    for a in args {
                        if let ExprNode::Const { path } = &*a.node {
                            entry.1.push(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::"));
                        }
                    }
                }
            }
        }
        for (model, m) in &app.macro_includes {
            out.entry(model.0.to_string()).or_default().1.push(m.0.to_string());
        }
        for c in &app.controllers {
            let entry = out.entry(c.name.0.to_string()).or_default();
            entry.0 = c.parent.as_ref().map(|p| p.0.to_string());
            entry.1.extend(crate::analyze::controller_includes(c).into_iter().map(|m| m.0.to_string()));
        }
        out
    }

    fn mixed_into_the_app(&self, app: &App) -> HashSet<String> {
        let mut out = HashSet::default();
        let owners = app.library_classes.iter().filter(|c| !self.is_gem(c)).map(|c| c.name.0.to_string()).chain(self.app_classes.keys().cloned());
        for owner in owners.collect::<Vec<_>>() {
            for a in self.ancestors(&owner).iter().skip(1) {
                out.insert(a.clone());
            }
        }
        out
    }

    /// A template of a gem class's action no call reaches, by Rails' `<class path>/<action>` (Devise's
    /// `devise/mailer/unlock_instructions` where no model is `:lockable`).
    fn unreached_action_view(&self, view: &str, reached: &Reached) -> bool {
        let Some((dir, action)) = view.rsplit_once('/') else { return false };
        self.names.iter().any(|c| {
            crate::naming::underscore(c) == dir
                && self.defined.contains(&(c.as_str(), false, action))
                && !reached.methods.contains(&(c.clone(), false, action.to_string()))
        })
    }

    fn is_gem(&self, c: &LibraryClass) -> bool {
        self.names.contains(c.name.0.as_str())
    }

    /// The values `@name` is assigned in class `c`'s methods.
    fn ivar_writes(&self, c: Option<&str>, name: &str) -> Vec<(&'a str, bool, &'a Expr)> {
        let Some(writes) = self.ivar_writes_by_name.get(name) else { return Vec::new() };
        match c {
            // (an instance of `c` runs its ancestors' writes, and one of a subclass the subclass's too)
            Some(c) => {
                let up = self.ancestors(c);
                writes
                    .iter()
                    .copied()
                    .filter(|(owner, _, _)| up.iter().any(|a| a == owner) || self.ancestors(owner).iter().any(|a| a == c))
                    .collect()
            }
            None => writes.clone(),
        }
    }

    fn collect_ivar_writes(entries: &HashMap<String, Vec<&'a LibraryClass>>) -> HashMap<&'a str, Vec<(&'a str, bool, &'a Expr)>> {
        fn walk<'e>(e: &'e Expr, out: &mut Vec<(&'e str, &'e Expr)>) {
            match &*e.node {
                ExprNode::Assign { target: LValue::Ivar { name }, value }
                | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => out.push((name.as_str(), value)),
                _ => {}
            }
            e.node.for_each_child(&mut |child| walk(child, out));
        }
        let mut by_name: HashMap<&'a str, Vec<(&'a str, bool, &'a Expr)>> = HashMap::default();
        // Each write with the class and side it is written in: its value's constants are that class's.
        // (a parameter default runs ahead of the body; a class-body write is the class side's)
        for class_entries in entries.values() {
            for entry in class_entries {
                let owner = entry.name.0.as_str();
                for m in entry.methods() {
                    let mut found = Vec::new();
                    walk(&m.body, &mut found);
                    for d in m.params.iter().filter_map(|p| p.default.as_ref()) {
                        walk(d, &mut found);
                    }
                    let side = m.receiver == MethodReceiver::Class;
                    for (name, value) in found {
                        by_name.entry(name).or_default().push((owner, side, value));
                    }
                }
                let mut found = Vec::new();
                for init in entry.ran.variables() {
                    walk(init, &mut found);
                }
                for (name, value) in found {
                    by_name.entry(name).or_default().push((owner, true, value));
                }
            }
        }
        by_name
    }

    fn const_values(&self, leaf: &str) -> &[&'a Expr] {
        self.const_values_by_leaf.get(leaf).map(Vec::as_slice).unwrap_or_default()
    }

    fn is_mutating_method(method: &str) -> bool {
        method.ends_with('!')
            || matches!(
                method,
                "<<" | "push" | "append" | "concat" | "replace" | "unshift" | "prepend" | "insert" | "clear" | "delete" | "delete_at"
                    | "delete_if" | "keep_if" | "pop" | "shift" | "fill" | "[]="
            )
    }

    /// Does a gem's code call a method that changes it on a constant of this name (`NAMES << :secret`)? Its
    /// written value is then not all it holds.
    fn const_mutated(&self, leaf: &str) -> bool {
        self.mutated_consts.get_or_init(|| self.collect_mutated_consts()).contains(leaf)
    }

    fn collect_mutated_consts(&self) -> HashSet<String> {
        #[derive(Copy, Clone, Eq, PartialEq, Hash)]
        enum AliasNode<'e> {
            Local(usize, &'e str),
            Ivar(&'e str),
            PrefixedVar(&'e str),
            ScopedIvar(usize, &'e str),
            ScopedPrefixedVar(usize, &'e str),
        }

        struct Graph<'e> {
            const_aliases: HashMap<AliasNode<'e>, HashSet<&'e str>>,
            reverse_edges: HashMap<AliasNode<'e>, Vec<AliasNode<'e>>>,
            mutated_nodes: Vec<AliasNode<'e>>,
            mutated_consts: HashSet<String>,
        }

        impl<'e> Graph<'e> {
            fn ivar_node(&mut self, scope: usize, name: &'e str, record_global_shared: bool) -> AliasNode<'e> {
                let trimmed = name.trim_start_matches('@');
                if record_global_shared {
                    AliasNode::Ivar(trimmed)
                } else {
                    let scoped = AliasNode::ScopedIvar(scope, trimmed);
                    self.reverse_edges.entry(scoped).or_default().push(AliasNode::Ivar(trimmed));
                    scoped
                }
            }

            fn prefixed_var_node(&mut self, scope: usize, name: &'e str, record_global_shared: bool) -> AliasNode<'e> {
                if record_global_shared {
                    AliasNode::PrefixedVar(name)
                } else {
                    let scoped = AliasNode::ScopedPrefixedVar(scope, name);
                    self.reverse_edges.entry(scoped).or_default().push(AliasNode::PrefixedVar(name));
                    scoped
                }
            }

            fn lvalue_node(&mut self, target: &'e LValue, scope: usize, record_global_shared: bool) -> Option<AliasNode<'e>> {
                match target {
                    LValue::Var { name, .. } if name.as_str().starts_with('@') => {
                        Some(self.prefixed_var_node(scope, name.as_str(), record_global_shared))
                    }
                    LValue::Var { name, .. } => Some(AliasNode::Local(scope, name.as_str())),
                    LValue::Ivar { name } => Some(self.ivar_node(scope, name.as_str(), record_global_shared)),
                    _ => None,
                }
            }

            fn expr_node(&mut self, expr: &'e Expr, scope: usize, record_global_shared: bool) -> Option<AliasNode<'e>> {
                match &*expr.node {
                    ExprNode::Var { name, .. } if name.as_str().starts_with('@') => {
                        Some(self.prefixed_var_node(scope, name.as_str(), record_global_shared))
                    }
                    ExprNode::Var { name, .. } => Some(AliasNode::Local(scope, name.as_str())),
                    ExprNode::Ivar { name } => Some(self.ivar_node(scope, name.as_str(), record_global_shared)),
                    _ => None,
                }
            }

            fn record_binding(&mut self, dst: AliasNode<'e>, value: &'e Expr, scope: usize, record_global_shared: bool) {
                if let ExprNode::Const { path } = &*value.node {
                    if let Some(leaf) = path.last() {
                        self.const_aliases.entry(dst).or_default().insert(leaf.as_str());
                    }
                } else if let Some(src) = self.expr_node(value, scope, record_global_shared)
                    && src != dst
                {
                    self.reverse_edges.entry(dst).or_default().push(src);
                }
            }

            fn record_params(&mut self, params: &'e [crate::dialect::Param], scope: usize, record_global_shared: bool) {
                for p in params {
                    if let Some(default) = p.default.as_ref() {
                        if !p.name.as_str().is_empty() && !p.name.as_str().starts_with('@') {
                            self.record_binding(AliasNode::Local(scope, p.name.as_str()), default, scope, record_global_shared);
                        }
                        self.scan(default, scope, record_global_shared);
                    }
                }
            }

            // A local, ivar, or class variable (`@@foo`, represented as `Var` with `@@` retained) a body assigns
            // the constant to is the same object: a mutation through it counts too (`list = NAMES; list << :secret`).
            fn scan(&mut self, e: &'e Expr, scope: usize, record_global_shared: bool) {
                if let ExprNode::Assign { target, value }
                | ExprNode::OpAssign {
                    target,
                    op: crate::expr::OpAssignOp::OrOr | crate::expr::OpAssignOp::AndAnd,
                    value,
                } = &*e.node
                {
                    if let Some(dst) = self.lvalue_node(target, scope, record_global_shared) {
                        self.record_binding(dst, value, scope, record_global_shared);
                    }
                }
                if let ExprNode::Lambda { extra_params, .. } = &*e.node {
                    for p in extra_params {
                        if let Some(default) = p.default.as_ref()
                            && !p.name.as_str().is_empty()
                            && !p.name.as_str().starts_with('@')
                        {
                            self.record_binding(AliasNode::Local(scope, p.name.as_str()), default, scope, record_global_shared);
                        }
                    }
                }
                if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node
                    && Gems::is_mutating_method(method.as_str())
                {
                    if let ExprNode::Const { path } = &*r.node {
                        if let Some(leaf) = path.last() {
                            self.mutated_consts.insert(leaf.as_str().to_string());
                        }
                    } else if let Some(node) = self.expr_node(r, scope, record_global_shared) {
                        self.mutated_nodes.push(node);
                    }
                }
                e.node.for_each_child(&mut |child| self.scan(child, scope, record_global_shared));
            }
        }

        let mut graph = Graph {
            const_aliases: HashMap::default(),
            reverse_edges: HashMap::default(),
            mutated_nodes: Vec::new(),
            mutated_consts: HashSet::default(),
        };
        let mut next_scope = 0usize;
        let mut scan_scope = |params: &'a [crate::dialect::Param], e: &'a Expr, record_global_shared: bool| {
            let scope = next_scope;
            next_scope += 1;
            graph.record_params(params, scope, record_global_shared);
            graph.scan(e, scope, record_global_shared);
        };

        for c in self.entries.values().flatten() {
            for m in c.methods() {
                scan_scope(&m.params, &m.body, true);
            }
            for e in c.ran.variables() {
                scan_scope(&[], e, true);
            }
            for e in c.calls() {
                scan_scope(&[], e, false);
            }
            for (_, v) in c.constants() {
                scan_scope(&[], v, false);
            }
        }
        if !graph.mutated_nodes.is_empty() && !graph.const_aliases.is_empty() {
            let mut visited: HashSet<AliasNode<'a>> = HashSet::default();
            let mut stack: Vec<AliasNode<'a>> = Vec::new();
            for node in graph.mutated_nodes {
                if visited.insert(node) {
                    stack.push(node);
                }
            }
            while let Some(node) = stack.pop() {
                if let Some(leaves) = graph.const_aliases.get(&node) {
                    for &leaf in leaves {
                        graph.mutated_consts.insert(leaf.to_string());
                    }
                }
                if let Some(srcs) = graph.reverse_edges.get(&node) {
                    for &src in srcs {
                        if visited.insert(src) {
                            stack.push(src);
                        }
                    }
                }
            }
        }
        graph.mutated_consts
    }

    fn known(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// The gem classes directly under `namespace` (`RailsSettings::Fields`).
    fn children_of(&self, namespace: &str) -> Vec<String> {
        let prefix = format!("{namespace}::");
        self.entries
            .keys()
            .filter(|name| name.strip_prefix(prefix.as_str()).is_some_and(|rest| !rest.contains("::")))
            // Not a class whose file requires a feature that is absent: it never exists for a string to name.
            .filter(|name| !self.unloadable.contains(name.as_str()))
            .map(|name| name.to_string())
            .collect()
    }

    /// A name read inside `context` may be any enclosing namespace's (`Atoms::Entity` in `Parslet`).
    fn resolve(&self, context: Option<&str>, name: &str) -> Option<String> {
        let name = name.trim_start_matches("::");
        let mut scope = context.unwrap_or("");
        loop {
            if !scope.is_empty() {
                let candidate = format!("{scope}::{name}");
                if self.known(&candidate) {
                    return Some(candidate);
                }
            }
            match scope.rsplit_once("::") {
                Some((outer, _)) => scope = outer,
                None if !scope.is_empty() => scope = "",
                None => break,
            }
        }
        self.known(name).then(|| name.to_string())
    }

    fn parent_of(&self, name: &str) -> Option<String> {
        let Some(entries) = self.entries.get(name) else {
            let written = self.app_classes.get(name)?.0.as_deref()?;
            return self.resolve(Some(name), written).or_else(|| self.app_classes.contains_key(written).then(|| written.to_string()));
        };
        entries.iter().find_map(|c| c.parent.as_ref()).and_then(|p| self.resolve(Some(name), p.0.as_str()))
    }

    fn includes_of(&self, name: &str) -> Vec<String> {
        let Some(entries) = self.entries.get(name) else {
            return self.app_classes.get(name).into_iter().flat_map(|(_, mixins)| mixins.iter()).filter_map(|m| self.resolve(Some(name), m)).collect();
        };
        entries.iter().flat_map(|c| c.includes()).filter_map(|m| self.resolve(Some(name), m.0.as_str())).collect()
    }

    /// The modules a class body `extend`s: their instance methods are the class's own class methods.
    fn extends_of(&self, name: &str) -> Vec<String> {
        self.body_mixins_of(name, "extend").into_iter().flatten().collect()
    }

    /// The modules a class body `prepend`s (redis's `RedisClient::Config.prepend(Redis::LibIdentity)`, read as an
    /// opening), in the order Ruby looks a method up in them ahead of the class: a later `prepend` first, and the
    /// arguments of one in the order written.
    fn prepends_of(&self, name: &str) -> Vec<String> {
        self.body_mixins_of(name, "prepend").into_iter().rev().flatten().collect()
    }

    /// Each `verb` call's modules, one list per call in source order.
    fn body_mixins_of(&self, name: &str, verb: &str) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        for c in self.entries.get(name).into_iter().flatten() {
            for call in c.calls() {
                let ExprNode::Send { recv, method, args, .. } = &*call.node else { continue };
                if method.as_str() != verb || !recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) {
                    continue;
                }
                let mut modules = Vec::new();
                for a in args {
                    if let ExprNode::Const { path } = &*a.node {
                        let written = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                        modules.extend(self.resolve(Some(name), &written));
                    }
                }
                out.push(modules);
            }
        }
        out
    }

    /// Whether a call on `target` may run a definition of `method`: one in the receiver's lineage, either way.
    fn may_answer(&self, target: &Target, method: &str) -> bool {
        let owners = self.owners.get(method).map(|o| o.as_slice()).unwrap_or_default();
        match target {
            Target::Virtual(c, _) if !c.starts_with('\u{0}') => {
                let lineage = self.ancestors(c);
                owners.iter().any(|o| lineage.iter().any(|a| a == o) || self.ancestors(o).contains(c))
            }
            Target::AppSelf => owners.iter().any(|o| self.app_mixins.contains(*o)),
            _ => true,
        }
    }

    /// The definition a call of `method` on `c`'s `side` runs: a class method may be an instance method of a module the class extends.
    fn lookup(&self, c: &str, side: bool, method: &str) -> Option<MethodKey> {
        let ancestors = self.ancestors_on(c, side);
        if let Some(owner) = ancestors.iter().find(|a| self.defined.contains(&(a.as_str(), side, method))) {
            return Some((owner.clone(), side, method.to_string()));
        }
        if !side {
            return None;
        }
        // A mailer answers `Mailer.welcome(user)` with its instance action, as ActionMailer's `method_missing` does.
        if self.inherits_action_mailer(c)
            && let Some(owner) = ancestors.iter().find(|a| self.defined.contains(&(a.as_str(), false, method)))
        {
            return Some((owner.clone(), false, method.to_string()));
        }
        for a in ancestors.iter() {
            for e in self.extends_of(a) {
                if let Some(b) = self.ancestors(&e).iter().find(|b| self.defined.contains(&(b.as_str(), false, method))) {
                    return Some((b.clone(), false, method.to_string()));
                }
            }
        }
        None
    }

    fn inherits_action_mailer(&self, c: &str) -> bool {
        let mut current = c.to_string();
        for _ in 0..32 {
            let written = self.entries.get(current.as_str()).and_then(|e| e.iter().find_map(|lc| lc.parent.clone()));
            let Some(written) = written else { return false };
            if written.0.as_str().trim_start_matches("::") == "ActionMailer::Base" {
                return true;
            }
            match self.resolve(Some(&current), written.0.as_str()) {
                Some(next) => current = next,
                None => return false,
            }
        }
        false
    }

    /// Method resolution order, as Ruby looks a method up: the class, its modules, then its parent's.
    fn ancestors(&self, name: &str) -> Rc<[String]> {
        self.ancestors_on(name, false)
    }

    /// The lookup order of `name`'s instance methods, or of its class methods (`class_side`), which a module it
    /// prepends does not answer: `C.prepend(M)` gives `C` none of `M`'s singleton methods.
    fn ancestors_on(&self, name: &str, class_side: bool) -> Rc<[String]> {
        let key = (name.to_string(), class_side);
        if let Some(cached) = self.ancestors_cache.borrow().get(&key) {
            return cached.clone();
        }
        let mut out: Vec<String> = Vec::new();
        let mut current = Some(name.to_string());
        let mut guard = 0;
        while let Some(c) = current {
            guard += 1;
            if guard > 64 || out.contains(&c) {
                break;
            }
            if !class_side {
                for m in self.prepends_of(&c) {
                    self.module_lineage(&m, &mut out, 0);
                }
            }
            out.push(c.clone());
            let mut stack = self.includes_of(&c);
            stack.reverse();
            while let Some(m) = stack.pop() {
                if !out.contains(&m) {
                    if !class_side {
                        for p in self.prepends_of(&m) {
                            self.module_lineage(&p, &mut out, 0);
                        }
                    }
                    if !out.contains(&m) {
                        out.push(m.clone());
                    }
                    let mut more = self.includes_of(&m);
                    more.reverse();
                    stack.extend(more);
                }
            }
            current = self.parent_of(&c);
        }
        let found: Rc<[String]> = out.into();
        self.ancestors_cache.borrow_mut().insert(key, found.clone());
        found
    }

    /// A mixed-in module's place in a lookup order: what it prepends, itself, then what it includes.
    fn module_lineage(&self, m: &str, out: &mut Vec<String>, depth: usize) {
        if depth > 16 || out.iter().any(|a| a == m) {
            return;
        }
        for p in self.prepends_of(m) {
            self.module_lineage(&p, out, depth + 1);
        }
        out.push(m.to_string());
        for i in self.includes_of(m) {
            self.module_lineage(&i, out, depth + 1);
        }
    }

    /// What loads with a reached class: its parent, its modules and the namespaces enclosing it.
    fn loads_with(&self, c: &str) -> Vec<String> {
        let mut more: Vec<String> = Vec::new();
        more.extend(self.parent_of(c));
        more.extend(self.includes_of(c));
        more.extend(self.prepends_of(c));
        more.extend(self.extends_of(c));
        let mut outer = c;
        while let Some((o, _)) = outer.rsplit_once("::") {
            if self.known(o) {
                more.push(o.to_string());
            }
            outer = o;
        }
        more
    }

    /// The bodies outside the gems, and the app's own classes, `self` known in their methods.
    fn roots(&self, app: &App) -> (Vec<Call>, Vec<Const>, Vec<String>) {
        let mut s = Scan::new(None, Some(self));
        // Not from a gem controller no route dispatches to: what it calls is never run.
        let unrouted = crate::ingest::unreachable_views::unrouted_gem_controllers(app);
        // The controllers' bodies, not their files: a library class beside one in the file is still reached.
        // Match fileless (`FileId(0)`) synthesized bodies by pointer identity rather than byte offsets so
        // unrelated generated snippets (`<validates_with>`, `<delegate>`, ...) never collide on `FileId(0)`.
        let mut dead_spans: Vec<crate::span::Span> = Vec::new();
        let mut dead_ptrs: HashSet<*const crate::expr::Expr> = HashSet::default();
        for c in app.controllers.iter().filter(|c| unrouted.contains(c.name.0.as_str())) {
            for body in c.actions().map(|a| &a.body).chain(c.class_methods().map(|m| &m.body)) {
                dead_ptrs.insert(body as *const crate::expr::Expr);
                if body.span.file.0 != 0 {
                    dead_spans.push(body.span);
                }
            }
            for param in c.class_methods().flat_map(|m| &m.params) {
                if let Some(default) = &param.default {
                    dead_ptrs.insert(default as *const crate::expr::Expr);
                }
            }
        }
        let in_dead = |e: &crate::expr::Expr| {
            dead_ptrs.contains(&(e as *const crate::expr::Expr))
                || (e.span.file.0 != 0
                    && dead_spans
                        .iter()
                        .any(|d| d.file == e.span.file && d.start <= e.span.start && e.span.end <= d.end))
        };
        // Not every body in a gem's files: what a file runs as it loads (`ingest::gem_load_program`) and its `app/` controllers are no library class's, so the walk never reads them.
        let mut walked: HashMap<FileId, Vec<(u32, u32)>> = HashMap::default();
        for c in app.library_classes.iter().filter(|c| self.is_gem(c)) {
            let spans = c.methods().map(|m| m.body.span)
                .chain(c.constants().map(|(_, v)| v.span))
                .chain(c.calls().map(|e| e.span))
                .chain(c.ran.variables().map(|e| e.span));
            for span in spans.filter(|s| s.file.0 != 0) {
                walked.entry(span.file).or_default().push((span.start, span.end));
            }
        }
        let in_walked = |span: &crate::span::Span| walked.get(&span.file).is_some_and(|w| w.iter().any(|(start, end)| *start <= span.start && span.end <= *end));
        crate::lower::for_each_emit_body_ref(app, &mut |e| {
            if (e.span.file.0 == 0 || !mounted(app, e.span.file) || !in_walked(&e.span)) && !in_dead(e) {
                s.body(e, &[]);
            }
        });
        // What a gem's file runs as it loads (`app.file_programs`, the boot's): Devise's `OmniAuth.config.on_failure =
        // proc { … Devise::Mapping.find_by_path!(…) … }` calls into the gem when a provider fails.
        fn program_bodies<'e>(items: &'e [crate::app::ProgramItem], out: &mut Vec<&'e crate::expr::Expr>) {
            for item in items {
                match item {
                    crate::app::ProgramItem::Statement(e) => out.push(e),
                    crate::app::ProgramItem::Branch { condition, then_items, else_items, .. } => {
                        out.push(condition);
                        program_bodies(then_items, out);
                        program_bodies(else_items, out);
                    }
                    _ => {}
                }
            }
        }
        let mut loaded = Vec::new();
        // Not every program: a file nothing loads (Devise's `strategies/rememberable`, which only the model module requires) runs none of it.
        for program in app.file_programs.iter().filter(|p| app.gem_loaded_files.contains(&crate::ingest::normalize_source(&p.source))) {
            program_bodies(&program.items, &mut loaded);
        }
        for e in loaded {
            s.body(e, &[]);
        }
        let (mut calls, mut consts) = (s.calls, s.consts);
        let mut live = Vec::new();
        for c in app.library_classes.iter().filter(|c| !self.is_gem(c)) {
            live.push(c.name.0.to_string());
            let name = c.name.0.as_str();
            for m in c.methods() {
                let mut s = Scan::new(Some((name, m.receiver == MethodReceiver::Class, m.name.as_str())), Some(self));
                s.method(m);
                calls.extend(s.calls);
                consts.extend(s.consts);
            }
        }
        for m in &app.models {
            if let Some(p) = &m.parent {
                consts.push((None, p.0.to_string()));
            }
            // What the record runs as it saves: `after_update :send_email_changed_notification` names a method of its own.
            for item in &m.body {
                if let crate::dialect::ModelBodyItem::Callback { callback, .. } = item {
                    calls.extend(callback.targets.iter().map(|t| (Target::Virtual(m.name.0.to_string(), false), t.to_string())));
                }
                // `validates_with` expands after shaking; keep referenced source-gem validators reachable.
                if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item
                    && let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                    && method.as_str() == "validates_with"
                {
                    for arg in args {
                        if let ExprNode::Const { path } = &*arg.node {
                            let written = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                            if !written.is_empty() {
                                consts.push((Some(m.name.0.to_string()), written.clone()));
                                calls.push((Target::Virtual(written.clone(), false), "validate".to_string()));
                                calls.push((Target::Virtual(written, false), "validate_each".to_string()));
                            }
                        }
                    }
                }
            }
        }
        // `each_validator::expand` runs after shaking; keep resolved source-gem
        // `ActiveModel::EachValidator` classes and their entrypoints reachable.
        for call in &app.each_validator_calls {
            for (_key, class) in &call.keys {
                consts.push((None, class.clone()));
                calls.push((Target::Virtual(class.clone(), false), "validate_each".to_string()));
                calls.push((Target::Virtual(class.clone(), false), "validate".to_string()));
            }
        }
        // A template runs as a method of `ActionView::Base`: what a gem mixes into it (`on_load(:action_view) { include
        // SimpleForm::ActionViewExtensions::FormHelper }`) answers the template's receiverless calls.
        if !app.views.is_empty() && app.library_classes.iter().any(|c| c.name.0.as_str() == "ActionView::Base") {
            consts.push((None, "ActionView::Base".to_string()));
        }
        // And a request answers what a gem's Railtie mixes into it (rack-user_agent's `request.os`).
        if app.library_classes.iter().any(|c| c.name.0.as_str() == "ActionDispatch::Request") {
            consts.push((None, "ActionDispatch::Request".to_string()));
        }
        // Not only the app's code: the stack builds each middleware (`Warden::Manager.new(app) { … }`) and calls it.
        for class in app.gem_middlewares.iter().chain(&app.app_outermost_middlewares) {
            consts.push((None, class.clone()));
        }
        // The runtime's delivery calls the dispatch a root mailer gets (`ingest::mail_delivery_classes`), a gem's
        // (`Devise::Mailer`) too, though no code of the app names it.
        if app.library_classes.iter().any(|c| c.methods().any(|m| m.name.as_str() == "__deliver_through")) {
            calls.push((Target::Any, "__deliver_through".to_string()));
        }
        if app.mail_hooks.wanted() {
            calls.push((Target::Any, "__intercept".to_string()));
            calls.push((Target::Any, "__observe".to_string()));
        }
        // Then Rails finalizes the routes (`ActionDispatch::Routing::RouteSet.finalize_app!`), which a gem prepends to.
        if !app.gem_middlewares.is_empty() {
            calls.push((Target::Any, "finalize!".to_string()));
        }
        // Not parsed: the block is Ruby source, so every name called on something in it is reached on any receiver.
        for block in app.gem_middleware_blocks.values().chain(app.gem_middleware_args.values()) {
            for name in called_names(block) {
                calls.push((Target::Any, format!("{BLOCK}{name}")));
                // Not parsed, so what it passes is not known either.
                if self.sinks.contains(name.as_str()) {
                    calls.push((Target::Any, format!("{ARG}{name}\u{1}*\u{1}?")));
                }
                calls.push((Target::Any, name));
            }
        }
        // Loaded where the app mixes them in; and the models and controllers, so a module's call on `self` reaches them.
        live.extend(self.app_mixins.iter().filter(|m| self.names.contains(*m)).cloned());
        live.extend(self.app_classes.keys().cloned());
        // Nothing names `true`'s class, yet a call on a value of no settled type may be on it (Liquid's `TrueClass#to_liquid`).
        live.extend(["TrueClass", "FalseClass", "NilClass"].iter().filter(|n| self.names.contains(**n)).map(|n| n.to_string()));
        (calls, consts, live)
    }

    /// A reached gem class's body runs as it loads, and Ruby may call its implicit methods at any time.
    fn class_body(&self, c: &str) -> (Vec<MethodKey>, Vec<Call>, Vec<Const>) {
        let mut implicit = Vec::new();
        for entry in self.entries.get(c).into_iter().flatten() {
            for m in entry.methods().filter(|m| IMPLICIT.contains(&m.name.as_str())) {
                implicit.push((c.to_string(), m.receiver == MethodReceiver::Class, m.name.to_string()));
            }
        }
        let mut s = Scan::new(Some((c, true, "")), Some(self));
        // A reached validator class (`< ActiveModel::Validator` / `EachValidator`)
        // is invoked by the framework through instance-side `validate`, `validate_each`,
        // and `prepare_value_for_validation`. Emit target calls so MRO lookup retains
        // implementations defined on the validator, its superclasses, or its mixins.
        if self.is_validator_class(c) {
            for cb in ["validate", "validate_each", "prepare_value_for_validation"] {
                s.calls.push((Target::Virtual(c.to_string(), false), cb.to_string()));
            }
        }
        for entry in self.entries.get(c).into_iter().flatten() {
            for (_, value) in entry.constants() {
                scan(value, &mut s);
            }
            for call in entry.calls() {
                // Not an engine's `initializer "x" do … end`: what it runs at boot is the boot program's, which the reach reads as the app's own code.
                if matches!(&*call.node, crate::expr::ExprNode::Send { recv: None, method, block: Some(_), .. } if method.as_str() == "initializer") {
                    continue;
                }
                scan(call, &mut s);
            }
            // `@configuration = Configuration.new` in the body runs as the class loads, as a constant's value does.
            for init in entry.ran.variables() {
                scan(init, &mut s);
            }
        }
        (implicit, s.calls, s.consts)
    }

    /// A reached gem method's body is reached code.
    fn method_body(&self, (owner, side, name): &MethodKey) -> (Vec<Call>, Vec<Const>) {
        let mut s = Scan::new(Some((owner.as_str(), *side, name.as_str())), Some(self));
        for entry in self.entries.get(owner).into_iter().flatten() {
            for m in entry.methods().filter(|m| m.name.as_str() == name && (m.receiver == MethodReceiver::Class) == *side) {
                s.method(m);
            }
        }
        (s.calls, s.consts)
    }

    /// The methods of `c`'s own entries a name built as `pattern` ([`DYNAMIC`]'s) may call.
    fn built(&self, c: &str, pattern: &str) -> Vec<String> {
        self.entries
            .get(c)
            .into_iter()
            .flatten()
            .flat_map(|entry| entry.methods())
            .filter(|m| built_matches(m.name.as_str(), pattern))
            .map(|m| m.name.to_string())
            .collect()
    }

    /// The classes each class or module hears of as they load: one whose body hands itself or an instance to a method it has
    /// from there (jwt's `register_algorithm(new("HS256", …))`), or to that class's own (`Registry.add(self)`).
    fn registered_with(&self) -> HashMap<String, Vec<String>> {
        let itself = |e: &Expr| match &*e.node {
            ExprNode::SelfRef => true,
            ExprNode::Send { recv, method, .. } => method.as_str() == "new" && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)),
            _ => false,
        };
        // Not the statement alone: jwt's Ecdsa registers one of each curve in an `each_value` block.
        fn walk<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
            out.push(e);
            e.node.for_each_child(&mut |child| walk(child, out));
        }
        let mut out: HashMap<String, Vec<String>> = HashMap::default();
        for (name, entries) in &self.entries {
            if self.unloadable.contains(name) {
                continue;
            }
            let mut ran = Vec::new();
            entries.iter().flat_map(|c| c.calls()).for_each(|call| walk(call, &mut ran));
            for call in ran {
                let ExprNode::Send { recv, args, .. } = &*call.node else { continue };
                if !args.iter().any(itself) {
                    continue;
                }
                let with: Vec<String> = match recv.as_ref().map(|r| &*r.node) {
                    None | Some(ExprNode::SelfRef) => self.ancestors(name).iter().filter(|a| *a != name && self.names.contains(*a)).cloned().collect(),
                    Some(ExprNode::Const { path }) => {
                        let written = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                        // (`::Registry` is the top level's, whatever the class is nested in)
                        let rooted = path.first().is_some_and(|p| p.as_str().is_empty());
                        self.resolve((!rooted).then_some(name.as_str()), &written).into_iter().collect()
                    }
                    _ => continue,
                };
                for w in with {
                    let heard = out.entry(w).or_default();
                    if !heard.contains(name) {
                        heard.push(name.clone());
                    }
                }
            }
        }
        out
    }

    fn reach(&self, app: &App) -> Reached {
        let mut walk = Walk {
            gems: self,
            registered: self.registered_with(),
            classes: HashSet::default(),
            methods: HashSet::default(),
            calls: HashSet::default(),
            new_classes: Vec::new(),
            new_methods: Vec::new(),
            new_calls: Vec::new(),
            consts: Vec::new(),
            descendants: HashMap::default(),
            any: HashSet::default(),
            virtuals: HashMap::default(),
            dynamic: Vec::new(),
            wanted: HashMap::default(),
            passed: HashMap::default(),
        };
        let (calls, consts, live) = self.roots(app);

        for c in live {
            walk.class(c);
        }
        for call in calls {
            walk.call(call);
        }
        walk.consts = consts;
        walk.run();
        let blocks = blocks_passed(self, &walk.calls);
        Reached { classes: walk.classes, methods: walk.methods, blocks }
    }

    fn trim(&self, app: &App, reached: &Reached) -> Option<App> {
        let mut trimmed = app.clone();
        let before: usize = trimmed.library_classes.iter().map(|c| c.method_count() + 1).sum();
        let mut blocks_dropped = 0usize;
        trimmed.library_classes.retain(|c| !self.is_gem(c) || reached.classes.contains(c.name.0.as_str()));
        for c in trimmed.library_classes.iter_mut().filter(|c| self.names.contains(c.name.0.as_str())) {
            let owner_name = c.name.0.to_string();
            for m in c.methods_mut().filter(|m| !reached.may_pass_block(self, &owner_name, m.name.as_str())) {
                let before = m.body.clone();
                drop_block_given(&mut m.body);
                blocks_dropped += usize::from(m.body != before);
            }
            let before: HashSet<(bool, String)> =
                c.methods().map(|m| (m.receiver == MethodReceiver::Class, m.name.to_string())).collect();
            let owner = c.name.0.to_string();
            c.retain_methods(|m| {
                // Not one ingest proved never runs (`absence_guards`' gated classes), `initialize` included: no instance is made.
                if m.body.decisions & crate::expr::UNCALLED_DEFINER != 0 {
                    return false;
                }
                matches!(m.kind, AccessorKind::AttributeReader | AccessorKind::AttributeWriter)
                    || IMPLICIT.contains(&m.name.as_str())
                    || reached.methods.contains(&(owner.clone(), m.receiver == MethodReceiver::Class, m.name.to_string()))
            });
            let kept: HashSet<(bool, String)> =
                c.methods().map(|m| (m.receiver == MethodReceiver::Class, m.name.to_string())).collect();
            let dropped: HashSet<(bool, String)> = before.difference(&kept).cloned().collect();
            c.retain_calls_mut(|call| keeps_a_named_method(call, &dropped));
        }
        // A model's copy of a gem module's method (Devise's `Models.config` writers, copied onto `User`) goes with the
        // original: a call on the model reaches the original through the model's ancestors, so an unreached original
        // is a copy nothing calls.
        let mut copies_dropped = 0usize;
        for model in &mut trimmed.models {
            let name = model.name.0.to_string();
            model.body.retain(|item| {
                let crate::dialect::ModelBodyItem::Method { method: m, .. } = item else { return true };
                let side = m.receiver == MethodReceiver::Class;
                // Not the app's own `def`: a copy has a gem file's span, or none (a `class_eval` string's).
                let own = m.body.span.file.0 != 0 && !mounted(app, m.body.span.file);
                if own || IMPLICIT.contains(&m.name.as_str()) {
                    return true;
                }
                let Some(original) = self.lookup(&name, side, m.name.as_str()) else { return true };
                let keep = !self.names.contains(&original.0)
                    || reached.methods.contains(&original)
                    || reached.methods.contains(&(name.clone(), side, m.name.to_string()));
                copies_dropped += usize::from(!keep);
                keep
            });
        }
        let views_before = trimmed.views.len();
        // Nor a gem's template no request reaches (`ingest::unreachable_views`): view_component's preview pages,
        // whose routes the engine draws only for previews, call route helpers no route defines.
        let gem_view = |v: &crate::dialect::View| {
            app.source_path(v.body.span.file).is_some_and(|p| p.contains("/.roundhouse/source_gems/") || p.starts_with(".roundhouse/source_gems/"))
        };
        trimmed
            .views
            .retain(|v| !self.unreached_action_view(v.name.as_str(), reached) && !(app.unreachable_views.contains(&v.name) && gem_view(v)));
        let after: usize = trimmed.library_classes.iter().map(|c| c.method_count() + 1).sum();
        (after != before || copies_dropped > 0 || blocks_dropped > 0 || trimmed.views.len() != views_before).then_some(trimmed)
    }
}

/// Reach as it grows. A class waits in `new_classes` until it has answered
/// the calls made so far, a call in `new_calls` until the classes reached
/// so far have answered it, so each pair is met once, by whichever of the
/// two comes second.
struct Walk<'g, 'a> {
    gems: &'g Gems<'a>,
    /// [`Gems::registered_with`].
    registered: HashMap<String, Vec<String>>,
    classes: HashSet<String>,
    methods: HashSet<MethodKey>,
    calls: HashSet<Call>,
    new_classes: Vec<String>,
    new_methods: Vec<MethodKey>,
    new_calls: Vec<Call>,
    consts: Vec<Const>,
    /// The classes past `new_classes`, under each of their ancestors.
    descendants: HashMap<String, Vec<String>>,
    /// The method names called on a receiver of unknown type.
    any: HashSet<String>,
    /// The method names called on a class and its descendants, by class and side.
    virtuals: HashMap<(String, bool), HashSet<String>>,
    /// The calls by a built name: their target and the [`DYNAMIC`] pattern.
    dynamic: Vec<(Target, String)>,
    /// The targets of the [`PARAM`] calls, by method and index.
    wanted: HashMap<(String, String), Vec<Target>>,
    /// The encoded [`ARG`]s, by method and index.
    passed: HashMap<(String, String), Vec<String>>,
}

impl Walk<'_, '_> {
    fn run(&mut self) {
        loop {
            if let Some((context, name)) = self.consts.pop() {
                // A value constant (`CharacterClasses::UNRESERVED`) is its owner's: the owner's body defines it.
                if let Some(c) = self.gems.resolve(context.as_deref(), &name)
                    .or_else(|| name.rsplit_once("::").and_then(|(owner, _)| self.gems.resolve(context.as_deref(), owner)))
                {
                    self.class(c);
                }
            } else if let Some(c) = self.new_classes.pop() {
                self.answer_with_class(c);
            } else if let Some(call) = self.new_calls.pop() {
                self.answer_call(call);
            } else if let Some(key) = self.new_methods.pop() {
                if let Some(copies) = self.gems.model_copies.get(&key) {
                    let mut s = Scan::new(Some((key.0.as_str(), key.1, key.2.as_str())), Some(self.gems));
                    for m in copies {
                        s.method(m);
                    }
                    let (calls, consts) = (s.calls, s.consts);
                    self.found(calls, consts);
                } else if self.gems.names.contains(&key.0) {
                    let (calls, consts) = self.gems.method_body(&key);
                    self.found(calls, consts);
                }
            } else {
                break;
            }
        }
    }

    fn class(&mut self, c: String) {
        if self.classes.insert(c.clone()) {
            // A class with an `inherited` hook hears of each subclass as it loads (rack-attack's store proxies register so).
            if self.gems.defined.contains(&(c.as_str(), true, "inherited")) {
                let heirs: Vec<String> = self
                    .gems
                    .names
                    .iter()
                    .filter(|d| **d != c && !self.gems.unloadable.contains(*d) && self.gems.ancestors(d).contains(&c))
                    .cloned()
                    .collect();
                for heir in heirs {
                    self.class(heir);
                }
            }
            for one in self.registered.get(&c).cloned().unwrap_or_default() {
                self.class(one);
            }
            self.new_classes.push(c);
        }
    }

    fn method(&mut self, key: MethodKey) {
        if self.methods.insert(key.clone()) {
            self.new_methods.push(key);
        }
    }

    fn call(&mut self, call: Call) {
        if self.calls.insert(call.clone()) {
            self.new_calls.push(call);
        }
    }

    fn unnamed_module(&self, name: &str) -> bool {
        let is_module = self.gems.entries.get(name).is_some_and(|e| !e.is_empty() && e.iter().all(|c| c.is_module));
        if !is_module {
            return false;
        }
        let written = &self.gems.written_consts;
        !(written.contains(name) || name.match_indices("::").any(|(i, _)| written.contains(&name[i + 2..])))
    }

    fn found(&mut self, calls: Vec<Call>, consts: Vec<Const>) {
        for call in calls {
            self.call(call);
        }
        self.consts.extend(consts);
    }

    fn ancestors(&mut self, name: &str) -> Rc<[String]> {
        self.gems.ancestors_on(name, false)
    }

    fn ancestors_on(&mut self, name: &str, class_side: bool) -> Rc<[String]> {
        self.gems.ancestors_on(name, class_side)
    }

    /// The ancestor of `c` whose method of this name and side a call on `c` runs.
    fn owner(&mut self, c: &str, side: bool, method: &str) -> Option<String> {
        self.ancestors_on(c, side).iter().find(|a| self.gems.defined.contains(&(a.as_str(), side, method))).cloned()
    }

    fn answer(&mut self, c: &str, side: bool, method: &str) {
        if self.gems.model_copies.contains_key(&(c.to_string(), side, method.to_string())) {
            self.method((c.to_string(), side, method.to_string()));
        }
        if let Some(owner) = self.owner(c, side, method) {
            self.method((owner, side, method.to_string()));
        } else if let Some(key) = side.then(|| self.gems.lookup(c, side, method)).flatten() {
            self.method(key);
        }
    }

    fn answer_with_class(&mut self, d: String) {
        let ancestors = self.ancestors(&d);
        for a in ancestors.iter() {
            self.descendants.entry(a.clone()).or_default().push(d.clone());
        }
        // Calls on a receiver of unknown type: the names `d` answers that one was made with.
        let gems = self.gems;
        for a in ancestors.iter() {
            for entry in gems.entries.get(a.as_str()).into_iter().flatten() {
                for m in entry.methods() {
                    if self.any.contains(m.name.as_str()) && !(m.receiver == MethodReceiver::Class && self.unnamed_module(&d)) {
                        self.answer(&d, m.receiver == MethodReceiver::Class, m.name.as_str());
                    }
                }
            }
        }
        // Calls on one of its ancestors and the ancestor's descendants.
        for a in ancestors.iter() {
            for side in [false, true] {
                let Some(names) = self.virtuals.get(&(a.clone(), side)) else { continue };
                for method in names.clone() {
                    self.answer(&d, side, &method);
                }
            }
        }
        for (target, pattern) in self.dynamic.clone() {
            let answers = match &target {
                Target::Virtual(c, _) if !c.starts_with('\u{0}') => ancestors.contains(c),
                Target::AppSelf => gems.app_mixins.contains(&d),
                _ => true,
            };
            if answers {
                for name in gems.built(&d, &pattern) {
                    self.call((target.clone(), name));
                }
            }
        }
        for c in gems.loads_with(&d) {
            self.class(c);
        }
        if gems.names.contains(&d) {
            let (implicit, calls, consts) = gems.class_body(&d);
            for key in implicit {
                self.method(key);
            }
            self.found(calls, consts);
        }
    }

    fn answer_call(&mut self, (target, method): Call) {
        let gems = self.gems;
        if method.starts_with(BLOCK) || method.starts_with(FORWARD) {
            return;
        }
        if let Some((m, i, _)) = method.strip_prefix(PARAM).and_then(passed_key) {
            let key = (m.to_string(), i.to_string());
            let passed: Vec<String> = [&key, &(key.0.clone(), "*".to_string())].into_iter().flat_map(|k| self.passed.get(k).cloned().unwrap_or_default()).collect();
            self.wanted.entry(key).or_default().push(target.clone());
            for encoded in passed {
                self.call(passed_call(&target, &encoded));
            }
            return;
        }
        if let Some((m, i, encoded)) = method.strip_prefix(ARG).and_then(passed_key) {
            self.passed.entry((m.to_string(), i.to_string())).or_default().push(encoded.to_string());
            let targets: Vec<Target> =
                self.wanted.iter().filter(|((wm, wi), _)| wm == m && (i == "*" || wi == i)).flat_map(|(_, t)| t.clone()).collect();
            for t in targets {
                self.call(passed_call(&t, encoded));
            }
            return;
        }
        if let Some(pattern) = method.strip_prefix(DYNAMIC) {
            self.dynamic.push((target.clone(), pattern.to_string()));
            let classes: Vec<String> = match &target {
                Target::Virtual(c, _) if !c.starts_with('\u{0}') => self.descendants.get(c).cloned().unwrap_or_default(),
                Target::AppSelf => self.classes.iter().filter(|c| gems.app_mixins.contains(*c)).cloned().collect(),
                _ => self.classes.iter().cloned().collect(),
            };
            for c in classes {
                for name in gems.built(&c, pattern) {
                    self.call((target.clone(), name));
                }
            }
            return;
        }
        match target {
            Target::Any | Target::AppSelf => {
                if !self.any.insert(method.clone()) {
                    return;
                }
                let mut receivers: Vec<String> = Vec::new();
                let mut seen: HashSet<&str> = HashSet::default();
                for owner in gems.owners.get(method.as_str()).into_iter().flatten() {
                    for d in self.descendants.get(*owner).into_iter().flatten() {
                        if seen.insert(d.as_str()) {
                            receivers.push(d.clone());
                        }
                    }
                }
                for d in receivers {
                    for side in [false, true] {
                        // Not a module's own class-side method a constant of it never reaches: a module is no other
                        // object's class, so a receiver of unknown type answers it only as the module itself, a value the
                        // program reads somewhere (rack-protection's `Rack::Protection.new`, which nothing names).
                        if side && self.unnamed_module(&d) {
                            continue;
                        }
                        self.answer(&d, side, &method);
                    }
                }
            }
            Target::Super(c, side) => {
                let owner = next_definition(&self.ancestors_on(&c, side), &c, |a| gems.defined.contains(&(a, side, method.as_str())));
                if let Some(owner) = owner {
                    self.method((owner, side, method));
                } else if !side && gems.is_module(&c) {
                    let hosts: Vec<String> = gems.entries.keys().filter(|h| **h != c).cloned().collect();
                    let mut owners = Vec::new();
                    for host in hosts {
                        let lineage = self.ancestors(&host);
                        owners.extend(next_definition(&lineage, &c, |a| gems.defined.contains(&(a, false, method.as_str()))));
                    }
                    for owner in owners {
                        self.method((owner, false, method.clone()));
                    }
                }
            }
            Target::Virtual(c, side) => {
                // A constant receiver: resolved where it was written.
                let c = match c.strip_prefix('\u{0}').and_then(|rest| rest.split_once('\u{0}')) {
                    Some((context, name)) => match gems.resolve((!context.is_empty()).then_some(context), name) {
                        Some(resolved) => resolved,
                        // An app class a gem's code names (`User.serialize_into_session`): its gem mixins answer.
                        None if gems.app_classes.contains_key(name.trim_start_matches("::")) => name.trim_start_matches("::").to_string(),
                        None => return,
                    },
                    None => c,
                };
                if !self.virtuals.entry((c.clone(), side)).or_default().insert(method.clone()) {
                    return;
                }
                let mut receivers = self.descendants.get(&c).cloned().unwrap_or_default();
                receivers.push(c);
                for d in receivers {
                    self.answer(&d, side, &method);
                }
            }
        }
    }
}

/// Walk a body: the calls it makes and the classes it names.
struct Scan<'a> {
    context: Option<(&'a str, bool, &'a str)>,
    calls: Vec<Call>,
    consts: Vec<Const>,
    gems: Option<&'a Gems<'a>>,
    /// The names each local of the body walked may hold, wherever it is bound; `None` for any name.
    locals: HashMap<String, Option<Vec<Name>>>,
    params: &'a [crate::dialect::Param],
    /// The `&` parameter of the method walked, whose block a call may pass on ([`FORWARD`]).
    block_param: Option<&'a str>,
    described: HashSet<*const Expr>,
}

const DESCRIPTIONS: &[&str] = &["owner", "receiver", "name", "original_name", "source_location", "arity", "parameters"];

fn describes(body: &Expr, param: &str) -> bool {
    match &*body.node {
        ExprNode::Var { name, .. } | ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == param => return false,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() && DESCRIPTIONS.contains(&method.as_str()) && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == param) =>
        {
            return true;
        }
        _ => {}
    }
    let mut only = true;
    body.node.for_each_child(&mut |c| only = only && describes(c, param));
    only
}

impl<'a> Scan<'a> {
    fn new(context: Option<(&'a str, bool, &'a str)>, gems: Option<&'a Gems<'a>>) -> Self {
        Scan { context, calls: Vec::new(), consts: Vec::new(), gems, locals: HashMap::default(), params: &[], block_param: None, described: HashSet::default() }
    }

    /// A method's or a block of the app's body, its locals its own.
    fn body(&mut self, e: &Expr, params: &'a [crate::dialect::Param]) {
        self.locals = HashMap::default();
        bind_locals(e, self.gems, self.context, &mut self.locals);
        self.params = params;
        scan(e, self);
        for p in params.iter().filter_map(|p| p.default.as_ref()) {
            scan(p, self);
        }
        self.locals = HashMap::default();
        self.params = &[];
    }

    /// A method's body, the block it is given its own.
    fn method(&mut self, m: &'a crate::dialect::MethodDef) {
        self.block_param = m.block_param.as_ref().map(|p| p.name.as_str());
        self.body(&m.body, &m.params);
        self.block_param = None;
    }

    /// Not calls: Hashie's `Utils.method_information(method(key))` only asks the Method for its `source_location` and `owner`.
    fn note_described(&mut self, recv: Option<&Expr>, method: &str, args: &[Expr]) {
        let reads = |e: &Expr| {
            matches!(&*e.node, ExprNode::Send { method, args, block: None, .. } if matches!(method.as_str(), "method" | "public_method") && args.len() == 1)
        };
        if let Some(r) = recv.filter(|r| args.is_empty() && DESCRIPTIONS.contains(&method) && reads(r)) {
            self.described.insert(r);
        }
        let Some(ExprNode::Const { path }) = recv.map(|r| &*r.node) else { return };
        for (at, arg) in args.iter().enumerate().filter(|(_, a)| reads(a)) {
            let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
            let Some(entries) = self.gems.and_then(|g| g.entries.get(&g.resolve(self.context.map(|c| c.0), &name)?)) else { continue };
            let mut defs = entries.iter().flat_map(|c| c.methods()).filter(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == method).peekable();
            let asks = |m: &crate::dialect::MethodDef| {
                m.params.iter().take(at + 1).all(|p| !p.keyword && !p.rest && !p.forwarding) && m.params.get(at).is_some_and(|p| describes(&m.body, p.name.as_str()))
            };
            if defs.peek().is_some() && defs.all(asks) {
                self.described.insert(arg);
            }
        }
    }

    /// The method a call that passes `block` on hands its own block to: its `&` parameter, read as it came.
    fn forwarder(&self, block: &Expr) -> Option<String> {
        let ExprNode::Var { name, .. } = &*block.node else { return None };
        let (c, _, m) = self.context?;
        (self.block_param == Some(name.as_str()) && !m.is_empty() && !self.locals.contains_key(name.as_str()))
            .then(|| format!("{c}\u{1}{m}"))
    }

    /// The calls `send(name)` on `target` makes by `name`.
    /// `rest` is `None` when the arguments come later and are not known here (a `method(name)`'s call).
    fn send_by(&mut self, target: &Target, name: &Expr, rest: Option<&[Expr]>) {
        let mut names = names_of(name, &self.locals, self.gems, self.context, 2);
        // Not a parameter's callers: Ruby calls `method_missing` and its kin with no call site to read.
        let implicit = self.context.is_some_and(|(_, _, m)| IMPLICIT.contains(&m));
        let mut from_callers = false;
        if let ExprNode::Var { name: var, .. } = &*name.node
            && !implicit
        {
            let positional = self.params.iter().filter(|p| !p.keyword && !p.forwarding).collect::<Vec<_>>();
            if let Some(i) = positional.iter().position(|p| p.name == *var && !p.rest) {
                let reassigned = self.locals.get(var.as_str()).cloned();
                if let Some((_, _, m)) = self.context {
                    self.calls.push((target.clone(), format!("{PARAM}{m}\u{1}{i}")));
                    from_callers = true;
                }
                names = match positional[i].default.as_ref() {
                    Some(d) => names_of(d, &HashMap::default(), self.gems, self.context, 2),
                    None => Some(Vec::new()),
                };
                if let (Some(n), Some(more)) = (names.as_mut(), reassigned) {
                    match more {
                        Some(more) => n.extend(more),
                        None => names = None,
                    }
                }
            }
        }
        // What the send passes on, for a method of the name it may reach that calls by a parameter's name. Not to every
        // sink when the name comes from the callers and the receiver is of no known type: Devise's
        // `devise_mailer.send(notification, self, *args)` would hand its splat to every sink of every gem.
        let sinks: Vec<&str> = self.gems.map(|g| g.sinks.iter().copied().filter(|sink| match &names {
            Some(names) => names.iter().any(|n| match n {
                Name::Exact(e) => e == sink,
                Name::Built(prefix, suffix) => built_matches(sink, &format!("{prefix}\u{1}{suffix}")),
            }),
            None => g.may_answer(target, sink),
        } || (from_callers && !matches!(target, Target::Any) && g.may_answer(target, sink))).collect()).unwrap_or_default();
        for sink in sinks {
            self.pass(sink, rest);
        }
        match names {
            Some(names) => self.calls.extend(names.iter().map(|n| n.call(target))),
            None => self.calls.push((target.clone(), format!("{DYNAMIC}\u{1}"))),
        }
    }

    /// What a call to `method` passes, when some method of that name calls by a parameter's name.
    fn pass(&mut self, method: &str, args: Option<&[Expr]>) {
        if !self.gems.is_some_and(|g| g.sinks.contains(method)) {
            return;
        }
        let Some(args) = args else {
            self.calls.push((Target::Any, format!("{ARG}{method}\u{1}*\u{1}?")));
            return;
        };
        for (i, a) in args.iter().enumerate() {
            if matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::ForwardArgs) {
                self.calls.push((Target::Any, format!("{ARG}{method}\u{1}*\u{1}?")));
                return;
            }
            match names_of(a, &self.locals, self.gems, self.context, 2) {
                Some(names) => {
                    for n in names {
                        self.calls.push((Target::Any, format!("{ARG}{method}\u{1}{i}\u{1}{}", n.encode())));
                    }
                }
                None => self.calls.push((Target::Any, format!("{ARG}{method}\u{1}{i}\u{1}?"))),
            }
        }
    }
}

fn sends_by_parameter(e: &Expr, params: &[crate::dialect::Param]) -> bool {
    let mut found = false;
    fn walk(e: &Expr, params: &[crate::dialect::Param], found: &mut bool) {
        if *found {
            return;
        }
        if let ExprNode::Send { method, args, .. } = &*e.node {
            if matches!(method.as_str(), "send" | "public_send" | "__send__" | "method" | "public_method")
                && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Var { name, .. }) if params.iter().any(|p| p.name == *name))
            {
                *found = true;
                return;
            }
        }
        e.node.for_each_child(&mut |child| walk(child, params, found));
    }
    walk(e, params, &mut found);
    found
}

/// The names `e` may evaluate to; `None` when it could be any.
fn names_of(e: &Expr, locals: &HashMap<String, Option<Vec<Name>>>, gems: Option<&Gems<'_>>, context: Option<(&str, bool, &str)>, depth: u8) -> Option<Vec<Name>> {
    use crate::expr::InterpPart;
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(vec![Name::Exact(value.to_string())]),
        ExprNode::Lit { value: Literal::Str { value } } => Some(vec![Name::Exact(value.to_string())]),
        ExprNode::StringInterp { parts } => {
            let text = |p: Option<&InterpPart>| match p {
                Some(InterpPart::Text { value }) => value.clone(),
                _ => String::new(),
            };
            if parts.iter().all(|p| matches!(p, InterpPart::Text { .. })) {
                return Some(vec![Name::Exact(parts.iter().map(|p| text(Some(p))).collect())]);
            }
            Some(vec![Name::Built(text(parts.first()), text(parts.last()))])
        }
        ExprNode::Send { recv: Some(r), method, args, .. } if args.is_empty() && matches!(method.as_str(), "to_s" | "to_sym" | "to_str") => {
            names_of(r, locals, gems, context, depth)
        }
        ExprNode::Send { recv: Some(r), method, args, .. } if method.as_str() == "+" => match args.first().map(|a| &*a.node) {
            Some(ExprNode::Lit { value: Literal::Str { value } }) => {
                let prefixes: Vec<String> = match names_of(r, locals, gems, context, depth) {
                    Some(names) => names.into_iter().map(|n| match n {
                        Name::Exact(p) | Name::Built(p, _) => p,
                    }).collect(),
                    None => vec![String::new()],
                };
                Some(prefixes.into_iter().map(|p| Name::Built(p, value.to_string())).collect())
            }
            _ => None,
        },
        ExprNode::Var { name, .. } => locals.get(name.as_str()).cloned().flatten(),
        // `route(scope)` whose body is `:"new_#{scope}_session_url"`: the name the method returns.
        ExprNode::Send { recv, method, block: None, .. } if depth > 0 && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
            let (gems, (c, side, _)) = (gems?, context?);
            let body = gems.ancestors(c).iter().find_map(|a| {
                gems.entries.get(a.as_str()).into_iter().flatten().flat_map(|entry| entry.methods())
                    .find(|m| m.name == *method && (m.receiver == MethodReceiver::Class) == side)
                    .map(|m| (a.clone(), &m.body))
            })?;
            let mut last = body.1;
            // Not the tail's name alone when a `return` leaves earlier: `return :admin_home if admin?; :user_home`.
            let owner_ctx = Some((body.0.as_str(), side, ""));
            let mut early = Vec::new();
            let mut returned = Vec::new();
            collect_returns(last, &mut returned);
            for value in returned {
                early.extend(names_of(value, &HashMap::default(), Some(gems), owner_ctx, depth - 1)?);
            }
            loop {
                match &*last.node {
                    ExprNode::Seq { exprs } => last = exprs.last()?,
                    ExprNode::Return { value } => last = value,
                    _ => break,
                }
            }
            let mut names = names_of(last, &HashMap::default(), Some(gems), owner_ctx, depth - 1)?;
            names.extend(early);
            Some(names)
        }
        _ => None,
    }
}

/// The names the elements of `e` may be: an Array literal's, a gem constant's that holds one, what `select` and its kin
/// keep of them, and what a method of self's answers (`@filters ||= FILTERS.select { … }`); `None` when any.
fn elems_names(e: &Expr, gems: Option<&Gems<'_>>, context: Option<(&str, bool, &str)>, depth: u8) -> Option<Vec<Name>> {
    match &*e.node {
        // (a nil holds no names: iterating it raises)
        ExprNode::Lit { value: Literal::Nil } => Some(Vec::new()),
        ExprNode::Array { elements, .. } => elements.iter().try_fold(Vec::new(), |mut all, el| {
            all.extend(names_of(el, &HashMap::default(), gems, context, depth)?);
            Some(all)
        }),
        ExprNode::Send { recv: Some(r), method, .. }
            if matches!(method.as_str(), "select" | "filter" | "reject" | "sort" | "uniq" | "compact" | "to_a" | "freeze" | "dup" | "reverse") =>
        {
            // Not the builtin's elements where a gem reopens Array with its own of the name.
            if gems.is_some_and(|g| g.entries.get("Array").into_iter().flatten().any(|c| c.methods().any(|m| m.name == *method))) {
                return None;
            }
            elems_names(r, gems, context, depth)
        }
        ExprNode::Const { path } => {
            let gems = gems?;
            let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
            let (owner, leaf) = match name.rsplit_once("::") {
                Some((o, l)) => (Some(gems.resolve(context.map(|c| c.0), o)?), l.to_string()),
                None => (context.map(|c| c.0.to_string()), name.clone()),
            };
            let held = |o: &str| -> Vec<&Expr> {
                gems.entries.get(o).into_iter().flatten().flat_map(|c| c.constants()).filter(|(n, _)| n.as_str() == leaf).map(|(_, v)| v).collect()
            };
            // Not one owner when the body's class is not known (a root's walk): every gem class's constant of the name.
            let mut owner_name: Option<String> = None;
            let values: Vec<&Expr> = match owner {
                Some(owner) => {
                    let ancestors = gems.ancestors(&owner);
                    let (o, v) = std::iter::once(owner.as_str())
                        .chain(ancestors.iter().map(String::as_str))
                        .map(|o| (o, held(o)))
                        .find(|(_, v)| !v.is_empty())?;
                    owner_name = Some(o.to_string());
                    v
                }
                None => gems.const_values(&leaf).to_vec(),
            };
            if values.is_empty() || gems.const_mutated(&leaf) {
                return None;
            }
            // (in the defining class body's context: a constant its value names is that class's, a call its class method)
            let defining = owner_name.as_deref().map(|o| (o, true, ""));
            // (a level spent per initializer followed: `NAMES = NAMES.freeze` names itself)
            let depth = depth.checked_sub(1)?;
            values.into_iter().try_fold(Vec::new(), |mut all, v| {
                all.extend(elems_names(v, Some(gems), defining.or(context), depth)?);
                Some(all)
            })
        }
        ExprNode::Seq { exprs } => elems_names(exprs.last()?, gems, context, depth),
        // `@filters ||= …` keeps what another write stored: those writes' values too.
        ExprNode::OpAssign { target: crate::expr::LValue::Ivar { name }, value, .. } => {
            let mut names = elems_names(value, gems, context, depth)?;
            let gems = gems?;
            // (every gem class's writes of the name where the body's class is not known, a root's walk)
            for (owner, side, other) in gems.ivar_writes(context.map(|c| c.0), name.as_str()) {
                if !std::ptr::eq(other, value) {
                    // (one level spent per write followed: two memos that store each other cycle)
                    names.extend(elems_names(other, Some(gems), Some((owner, side, "")), depth.checked_sub(1)?)?);
                }
            }
            Some(names)
        }
        ExprNode::OpAssign { value, .. } | ExprNode::Assign { value, .. } => elems_names(value, gems, context, depth),
        // `@filters || (@filters = …)`: what the memo holds is what its write stores.
        ExprNode::BoolOp { left, right, .. } if matches!(&*left.node, ExprNode::Ivar { .. }) => elems_names(right, gems, context, depth),
        ExprNode::Send { recv, method, args, block: None, .. }
            if depth > 0 && args.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) =>
        {
            let gems = gems?;
            let Some((c, side, _)) = context else {
                // Not one class's when the body's class is not known (a root's walk): every gem method of the name.
                // Nor gems' alone where an app model defines it: that body's names are not read here.
                if gems.model_copies.keys().any(|(_, _, n)| n == method.as_str()) {
                    return None;
                }
                let bodies: Vec<(&str, bool, &Expr)> = gems
                    .owners
                    .get(method.as_str())
                    .into_iter()
                    .flatten()
                    .flat_map(|o| {
                        gems.entries
                            .get(*o)
                            .into_iter()
                            .flatten()
                            .flat_map(|entry| entry.methods())
                            .map(move |m| (*o, m))
                    })
                    .filter(|(_, m)| m.name == *method && m.params.is_empty())
                    .map(|(o, m)| (o, m.receiver == MethodReceiver::Class, &m.body))
                    .collect();
                if bodies.is_empty() {
                    return None;
                }
                return bodies.into_iter().try_fold(Vec::new(), |mut all, (o, side, body)| {
                    all.extend(elems_names_returned(body, Some(gems), Some((o, side, "")), depth - 1)?);
                    Some(all)
                });
            };
            let (owner, body) = gems.ancestors(c).iter().find_map(|a| {
                gems.entries.get(a.as_str()).into_iter().flatten().flat_map(|entry| entry.methods())
                    .find(|m| m.name == *method && (m.receiver == MethodReceiver::Class) == side)
                    .map(|m| (a.clone(), &m.body))
            })?;
            // Not an inherited body that calls on self: a subclass's override would answer there.
            if owner != c && calls_on_self(body) {
                return None;
            }
            // Nor a method a subclass of the body's class overrides: self there may be that subclass's instance.
            let overridden = gems.owners.get(method.as_str()).into_iter().flatten().any(|k| {
                *k != c
                    && gems.defined.contains(&(*k, side, method.as_str()))
                    && gems.ancestors_on(k, side).iter().any(|a| a == c)
            });
            if overridden {
                return None;
            }
            // In the defining class's context (a constant it names is its own), and every value it may return.
            elems_names_returned(body, Some(gems), Some((owner.as_str(), side, "")), depth - 1)
        }
        _ => None,
    }
}

/// Does `e` call a method on self (receiverless, or on `self`)?
fn calls_on_self(e: &Expr) -> bool {
    if let ExprNode::Send { recv, .. } = &*e.node
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found = found || calls_on_self(child));
    found
}

/// The names the elements of what method body `body` returns may be: its tail's and every `return`'s.
fn elems_names_returned(body: &Expr, gems: Option<&Gems<'_>>, context: Option<(&str, bool, &str)>, depth: u8) -> Option<Vec<Name>> {
    let mut returned = Vec::new();
    collect_returns(body, &mut returned);
    let mut names = elems_names(body, gems, context, depth)?;
    for value in returned {
        names.extend(elems_names(value, gems, context, depth)?);
    }
    Some(names)
}

/// The builtin classes a union of builtin values is of; `None` when a member may be any other object.
fn builtin_targets(variants: &[Ty]) -> Option<Vec<Target>> {
    let mut out: Vec<Target> = Vec::new();
    for v in variants {
        let names: &[&str] = match v {
            Ty::Int => &["Integer"],
            Ty::Float => &["Float"],
            Ty::Str => &["String"],
            Ty::Sym => &["Symbol"],
            Ty::Nil => &["NilClass"],
            Ty::Bool => &["TrueClass", "FalseClass"],
            Ty::Array { .. } | Ty::Tuple { .. } => &["Array"],
            Ty::Hash { .. } | Ty::Record { .. } => &["Hash"],
            _ => return None,
        };
        for n in names {
            let t = Target::Virtual(n.to_string(), false);
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn collect_returns<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    if let ExprNode::Return { value } = &*e.node {
        out.push(value);
    }
    e.node.for_each_child(&mut |c| collect_returns(c, out));
}

/// Every local `e` binds, with the names it may hold; any binding but a plain assignment holds any.
fn bind_locals(e: &Expr, gems: Option<&Gems<'_>>, context: Option<(&str, bool, &str)>, locals: &mut HashMap<String, Option<Vec<Name>>>) {
    use crate::expr::LValue;
    let mut bind = |name: &str, names: Option<Vec<Name>>| {
        let merged = match (locals.remove(name), names) {
            (None, n) => n,
            (Some(Some(mut a)), Some(b)) => {
                a.extend(b);
                Some(a)
            }
            _ => None,
        };
        locals.insert(name.to_string(), merged);
    };
    match &*e.node {
        // Not with the locals bound so far: one assigned later in the body may be read before.
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => bind(name.as_str(), names_of(value, &HashMap::default(), gems, context, 2)),
        ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => bind(name.as_str(), None),
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                if let LValue::Var { name, .. } = t {
                    bind(name.as_str(), None);
                }
            }
        }
        // `[:title, :body].map { |c| record.public_send(c) }` (lobsters' FullTextSearch, its columns spelled in at the
        // include), `FILTERS.select { … }`, `filters.all? { |property| … }` (mission_control's JobsRelation): the block's
        // first parameter holds each element's name.
        ExprNode::Send { recv: Some(r), method, block: Some(b), .. }
            if matches!(method.as_str(), "each" | "map" | "collect" | "flat_map" | "filter_map" | "select" | "filter" | "reject"
                | "any?" | "all?" | "none?" | "find" | "detect" | "each_with_index" | "each_with_object" | "sum" | "count")
                && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param, body, .. } = &*b.node
                && let Some(first) = params.first()
                // (not with a parameter default, which runs in the block and may write a local the body reads)
                && extra_params.iter().all(|p| p.default.is_none()) =>
        {
            // Not the receiver's elements where a gem reopens Array with its own iterator of the name.
            let reopened = gems.is_some_and(|g| g.entries.get("Array").into_iter().flatten().any(|c| c.methods().any(|m| m.name == *method)));
            let names = if reopened { None } else { elems_names(r, gems, context, 2) };
            bind(first.as_str(), names);
            for p in params.iter().skip(1).chain(extra_params.iter().map(|p| &p.name)).chain(block_param.iter()) {
                bind(p.as_str(), None);
            }
            bind_locals(r, gems, context, locals);
            if let ExprNode::Send { args, .. } = &*e.node {
                for a in args {
                    bind_locals(a, gems, context, locals);
                }
            }
            bind_locals(body, gems, context, locals);
            return;
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            for p in params.iter().chain(rest_param.iter()).chain(extra_params.iter().map(|p| &p.name)).chain(block_param.iter()) {
                bind(p.as_str(), None);
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |child| bind_locals(child, gems, context, locals));
}

/// What a call on `recv` may run on: the class it is of, and the other builtin classes a union receiver may be of
/// (`length[:dur]` of an Integer, String or bool).
fn receiver_targets(recv: Option<&Expr>, s: &Scan<'_>) -> (Target, Vec<Target>) {
    let mut also: Vec<Target> = Vec::new();
    let target = match recv {
        None => s.context.map_or(Target::Any, |(c, side, _)| Target::Virtual(c.to_string(), side)),
        Some(r) => match &*r.node {
            ExprNode::SelfRef => s.context.map_or(Target::Any, |(c, side, _)| Target::Virtual(c.to_string(), side)),
            ExprNode::Const { path } => {
                let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                Target::Virtual(format!("\u{0}{}\u{0}{name}", s.context.map_or("", |c| c.0)), true)
            }
            // `self.class.m` in an instance method: the class side of self's class (rack-attack's `self.class.default_store`).
            ExprNode::Send { recv: inner, method: m, args: a, .. }
                if m.as_str() == "class" && a.is_empty() && inner.as_ref().is_none_or(|i| matches!(&*i.node, ExprNode::SelfRef)) =>
            {
                s.context.map_or(Target::Any, |(c, side, _)| if side { Target::Any } else { Target::Virtual(c.to_string(), true) })
            }
            _ => match r.ty.as_ref().map(Ty::peel_nilable) {
                // A class value's class: its class methods.
                Some(Ty::Class { id, args }) if id.0.as_str() == "Class" => match args.first() {
                    Some(Ty::Class { id, .. }) => Target::Virtual(id.0.to_string(), true),
                    _ => Target::Any,
                },
                Some(Ty::Class { id, .. }) => Target::Virtual(id.0.to_string(), false),
                // Not any receiver: a builtin's methods are its own, and only a gem reopening that class could answer.
                Some(Ty::Array { .. } | Ty::Tuple { .. }) => Target::Virtual("Array".to_string(), false),
                Some(Ty::Hash { .. } | Ty::Record { .. }) => Target::Virtual("Hash".to_string(), false),
                Some(Ty::Str) => Target::Virtual("String".to_string(), false),
                Some(Ty::Sym) => Target::Virtual("Symbol".to_string(), false),
                Some(Ty::Int) => Target::Virtual("Integer".to_string(), false),
                Some(Ty::Union { variants }) => match builtin_targets(variants) {
                    Some(mut all) => {
                        let first = all.remove(0);
                        also = all;
                        first
                    }
                    None => Target::Any,
                },
                _ => Target::Any,
            },
        },
    };
    (target, also)
}

/// The methods an assignment to `target` calls: its writer, and its reader too where `read` (`self[:kid] ||= …`).
fn scan_write(target: &crate::expr::LValue, read: bool, s: &mut Scan<'_>) {
    let (recv, name) = match target {
        crate::expr::LValue::Attr { recv, name } => (recv, name.as_str()),
        crate::expr::LValue::Index { recv, .. } => (recv, "[]"),
        _ => return,
    };
    let (on, also) = receiver_targets(Some(recv), s);
    for t in std::iter::once(on).chain(also) {
        if read {
            s.calls.push((t.clone(), name.to_string()));
        }
        s.calls.push((t, format!("{name}=")));
    }
}

fn scan(e: &Expr, s: &mut Scan<'_>) {
    match &*e.node {
        ExprNode::Const { path } => {
            let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
            s.consts.push((s.context.map(|c| c.0.to_string()), name));
        }
        // A gem class named by a string, as `constantize` takes one (Devise's `@@mailer = "Devise::Mailer"`).
        // Rooted too (doorkeeper's `default = "::Doorkeeper::SecretStoring::Sha256Hash"`).
        ExprNode::Lit { value: Literal::Str { value } }
            if value.trim_start_matches("::").starts_with(|c: char| c.is_ascii_uppercase())
                && value.chars().all(|c| c.is_ascii_alphanumeric() || c == ':' || c == '_')
                && s.gems.is_some_and(|g| g.known(value.trim_start_matches("::"))) =>
        {
            s.consts.push((None, value.trim_start_matches("::").to_string()));
        }
        // A gem class named by a string built on a namespace (`"::RailsSettings::Fields::#{field_class_name}"` that
        // rails-settings-cached `const_get`s): any class directly under it may be the one.
        ExprNode::StringInterp { parts }
            if let Some(crate::expr::InterpPart::Text { value }) = parts.first()
                && let Some(namespace) = value.trim_start_matches("::").strip_suffix("::")
                && namespace.starts_with(|c: char| c.is_ascii_uppercase())
                && namespace.chars().all(|c| c.is_ascii_alphanumeric() || c == ':' || c == '_')
                && let Some(gems) = s.gems =>
        {
            for child in gems.children_of(namespace) {
                s.consts.push((None, child));
            }
        }
        ExprNode::Send { recv, method, args, block, .. } => {
            s.note_described(recv.as_ref(), method.as_str(), args);
            let (target, also) = receiver_targets(recv.as_ref(), s);
            let by_name = matches!(method.as_str(), "send" | "public_send" | "__send__" | "method" | "public_method" | "respond_to?" | "instance_method");
            s.calls.push((target.clone(), method.as_str().to_string()));
            for t in &also {
                s.calls.push((t.clone(), method.as_str().to_string()));
            }
            if block.is_some() {
                let named: Vec<String> = match args.first().map(|a| &*a.node) {
                    _ if !matches!(method.as_str(), "send" | "public_send" | "__send__") => vec![method.as_str().to_string()],
                    Some(ExprNode::Lit { value: Literal::Sym { value } }) => vec![value.as_str().to_string()],
                    // Not every method's when the receiver's class is known: one of its lineage's (`Class\u{1}*`).
                    _ => vec!["*".to_string()],
                };
                let forwarder = block.as_ref().and_then(|b| s.forwarder(b));
                // For each class a union receiver may be of, as its call is.
                for t in std::iter::once(&target).chain(also.iter()) {
                    let on = match t {
                        Target::Virtual(c, _) if !c.starts_with('\u{0}') => Some(c.clone()),
                        _ => None,
                    };
                    let named: Vec<String> = match &on {
                        Some(c) => named.iter().map(|n| format!("{c}\u{1}{n}")).collect(),
                        None => named.clone(),
                    };
                    s.calls.extend(named.into_iter().map(|n| match &forwarder {
                        Some(from) => (Target::Any, format!("{FORWARD}{from}\u{2}{n}")),
                        None => (Target::Any, format!("{BLOCK}{n}")),
                    }));
                }
            }
            s.pass(method.as_str(), Some(args));
            // `after_update :send_email_changed_notification, if: :send_email_changed_notification?` in a class body
            // (a concern's `included do` too) names methods of its instances that the framework runs.
            let callback = method.as_str().starts_with("before_") || method.as_str().starts_with("after_")
                || method.as_str().starts_with("around_") || matches!(method.as_str(), "validate" | "validates_each");
            if callback && recv.is_none() && let Some((c, _, _)) = s.context {
                let mut named = Vec::new();
                for a in args {
                    match &*a.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => named.push(value.to_string()),
                        ExprNode::Hash { entries, .. } => named.extend(entries.iter().filter_map(|(k, v)| match (&*k.node, &*v.node) {
                            (ExprNode::Lit { value: Literal::Sym { value: key } }, ExprNode::Lit { value: Literal::Sym { value } })
                                if matches!(key.as_str(), "if" | "unless") => Some(value.to_string()),
                            _ => None,
                        })),
                        _ => {}
                    }
                }
                s.calls.extend(named.into_iter().map(|n| (Target::Virtual(c.to_string(), false), n)));
            }
            // `send(:name)`: a call by a name held as a Symbol.
            match args.first().map(|a| &*a.node) {
                Some(ExprNode::Lit { value: Literal::Sym { value } }) if by_name => {
                    s.calls.push((Target::Any, value.as_str().to_string()));
                    if matches!(method.as_str(), "send" | "public_send" | "__send__") {
                        s.pass(value.as_str(), Some(&args[1..]));
                    }
                }
                // Not dropped as unknown: svg-graph's `init_with` reaches its option writers by `send(key.to_s + "=", value)`,
                // and Doorkeeper's `Credentials.from_request` its readers by `self.method(method)` over a configured list.
                // Not a `method` read outside a gem method: Hashie's `method(method_key)` is also scanned with no context, where
                // it would reach every method of the app's mixins (Devise's class accessors on User, which nothing types).
                Some(_) if by_name
                    && !s.described.contains(&std::ptr::from_ref(e))
                    && (matches!(method.as_str(), "send" | "public_send" | "__send__")
                        || (s.context.is_some() && matches!(method.as_str(), "method" | "public_method"))) =>
                {
                    let own = s.context.is_none() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
                    let rest = if matches!(method.as_str(), "method" | "public_method") { None } else { Some(&args[1..]) };
                    s.send_by(if own { &Target::AppSelf } else { &target }, &args[0], rest);
                    for t in also.iter().filter(|_| !own) {
                        s.send_by(t, &args[0], rest);
                    }
                    // The Method is called later, maybe with a block (`method(name).call { … }`), as a `method(:name)` is.
                    if matches!(method.as_str(), "method" | "public_method") {
                        for t in std::iter::once(&target).chain(also.iter()) {
                            let every = match t {
                                Target::Virtual(c, _) if !c.starts_with('\u{0}') => format!("{c}\u{1}*"),
                                _ => "*".to_string(),
                            };
                            s.calls.push((Target::Any, format!("{BLOCK}{every}")));
                        }
                    }
                }
                _ => {}
            }
        }
        ExprNode::Assign { target, .. } => scan_write(target, false, s),
        ExprNode::OpAssign { target, .. } => scan_write(target, true, s),
        ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(|t| scan_write(t, false, s)),
        // `method(:name)` / `recv.method(:name)`: ingest's bound-method reference, a call by name later.
        ExprNode::MethodRef { recv, name } => {
            let target = match recv {
                None => s.context.map_or(Target::Any, |(c, side, _)| Target::Virtual(c.to_string(), side)),
                Some(r) => match &*r.node {
                    ExprNode::SelfRef => s.context.map_or(Target::Any, |(c, side, _)| Target::Virtual(c.to_string(), side)),
                    _ => Target::Any,
                },
            };
            s.calls.push((target, name.as_str().to_string()));
            // Called later with arguments no site here passes (`items.each(&method(:deliver))`), a block among them.
            s.pass(name.as_str(), None);
            s.calls.push((Target::Any, format!("{BLOCK}{name}")));
        }
        ExprNode::Super { args, .. } => {
            if let Some((c, side, m)) = s.context {
                s.calls.push((Target::Super(c.to_string(), side), m.to_string()));
                s.pass(m, args.as_deref());
                // A bare `super` hands on the block the method was given.
                s.calls.push((Target::Any, format!("{BLOCK}{m}")));
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |child| scan(child, s));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_target::BuildTarget;
    use std::path::{Path, PathBuf};

    /// The fixpoint the worklist replaced: every round walks every call
    /// against every reached class. Kept as the oracle the worklist must
    /// agree with.
    fn reference(gems: &Gems<'_>, app: &App) -> Reached {
        let gem_names = &gems.names;
        let entries = &gems.entries;
        let known = |name: &str| gems.known(name);
        let resolve = |context: Option<&str>, name: &str| gems.resolve(context, name);
        let parent_of = |name: &str| gems.parent_of(name);
        let includes_of = |name: &str| gems.includes_of(name);
        let ancestors = |name: &str| gems.ancestors(name);
        let defines = |owner: &str, class_side: bool, method: &str| {
            entries.get(owner).into_iter().flatten().any(|c| {
                c.methods().any(|m| m.name.as_str() == method && (m.receiver == MethodReceiver::Class) == class_side)
            })
        };
        let registered = gems.registered_with();
        let (mut calls, mut consts, live) = gems.roots(app);
        let mut live_classes: HashSet<String> = live.into_iter().collect();
        let mut live_methods: HashSet<MethodKey> = HashSet::default();
        let mut scanned_methods: HashSet<MethodKey> = HashSet::default();
        let mut scanned_bodies: HashSet<String> = HashSet::default();
        loop {
            let mut changed = false;
            for (context, name) in std::mem::take(&mut consts) {
                if let Some(c) = resolve(context.as_deref(), &name)
                    .or_else(|| name.rsplit_once("::").and_then(|(owner, _)| resolve(context.as_deref(), owner)))
                    && live_classes.insert(c)
                {
                    changed = true;
                }
            }
            loop {
                let mut more: Vec<String> = Vec::new();
                for c in &live_classes {
                    more.extend(parent_of(c));
                    more.extend(includes_of(c));
                    more.extend(gems.extends_of(c));
                    if defines(c, true, "inherited") {
                        more.extend(gem_names.iter().filter(|d| *d != c && ancestors(d).contains(c)).cloned());
                    }
                    more.extend(registered.get(c).into_iter().flatten().cloned());
                    let mut outer = c.as_str();
                    while let Some((o, _)) = outer.rsplit_once("::") {
                        if known(o) {
                            more.push(o.to_string());
                        }
                        outer = o;
                    }
                }
                let before = live_classes.len();
                live_classes.extend(more);
                if live_classes.len() == before {
                    break;
                }
                changed = true;
            }
            for c in live_classes.clone() {
                if gem_names.contains(&c) && scanned_bodies.insert(c.clone()) {
                    for entry in entries.get(&c).into_iter().flatten() {
                        for m in entry.methods().filter(|m| IMPLICIT.contains(&m.name.as_str())) {
                            live_methods.insert((c.clone(), m.receiver == MethodReceiver::Class, m.name.to_string()));
                        }
                    }
                    if gems.is_validator_class(&c) {
                        for cb in ["validate", "validate_each", "prepare_value_for_validation"] {
                            calls.push((Target::Virtual(c.clone(), false), cb.to_string()));
                        }
                    }
                    for entry in entries.get(&c).into_iter().flatten() {
                        let mut s = Scan::new(Some((c.as_str(), true, "")), Some(gems));
                        for (_, value) in entry.constants() {
                            scan(value, &mut s);
                        }
                        for call in entry.calls() {
                            if matches!(&*call.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if method.as_str() == "initializer") {
                                continue;
                            }
                            scan(call, &mut s);
                        }
                        for init in entry.ran.variables() {
                            scan(init, &mut s);
                        }
                        calls.extend(s.calls);
                        consts.extend(s.consts);
                    }
                    changed = true;
                }
            }
            let mut reached: Vec<MethodKey> = Vec::new();
            let mut named: Vec<(Target, String)> = Vec::new();
            let paired = pair_passed(&calls);
            for (target, method) in &paired {
                let Some(pattern) = method.strip_prefix(DYNAMIC) else { continue };
                let classes: Vec<&String> = match target {
                    Target::Virtual(c, _) if !c.starts_with('\u{0}') => live_classes.iter().filter(|d| ancestors(d).contains(c)).collect(),
                    Target::AppSelf => live_classes.iter().filter(|d| gems.app_mixins.contains(*d)).collect(),
                    _ => live_classes.iter().collect(),
                };
                for c in classes {
                    for entry in entries.get(c.as_str()).into_iter().flatten() {
                        for m in entry.methods().filter(|m| built_matches(m.name.as_str(), pattern)) {
                            named.push((target.clone(), m.name.to_string()));
                        }
                    }
                }
            }
            for (target, method) in paired.iter().filter(|(_, m)| !m.starts_with(DYNAMIC)).chain(named.iter()) {
                let (receivers, class_side): (Vec<String>, bool) = match target {
                    Target::Any | Target::AppSelf => {
                        for c in &live_classes {
                            for side in [false, true] {
                                reached.extend(gems.lookup(c, side, method));
                            }
                        }
                        continue;
                    }
                    Target::Super(c, side) => {
                        if let Some(owner) = next_definition(&gems.ancestors_on(c, *side), c, |a| defines(a, *side, method)) {
                            reached.push((owner, *side, method.clone()));
                        } else if !*side && gems.is_module(c) {
                            for host in gems.entries.keys().filter(|h| *h != c) {
                                reached.extend(next_definition(&ancestors(host), c, |a| defines(a, false, method)).map(|o| (o, false, method.clone())));
                            }
                        }
                        continue;
                    }
                    Target::Virtual(c, side) => {
                        let c = match c.strip_prefix('\u{0}').and_then(|rest| rest.split_once('\u{0}')) {
                            Some((context, name)) => match resolve((!context.is_empty()).then_some(context), name) {
                                Some(resolved) => resolved,
                                None => continue,
                            },
                            None => c.clone(),
                        };
                        let descendants: Vec<String> =
                            live_classes.iter().filter(|d| ancestors(d).contains(&c)).cloned().chain(std::iter::once(c.clone())).collect();
                        (descendants, *side)
                    }
                };
                for d in receivers {
                    reached.extend(gems.lookup(&d, class_side, method));
                }
            }
            for key in reached {
                if live_methods.insert(key.clone()) {
                    changed = true;
                }
            }
            for key in live_methods.clone() {
                let (owner, side, name) = &key;
                if !gem_names.contains(owner) || !scanned_methods.insert(key.clone()) {
                    continue;
                }
                for entry in entries.get(owner).into_iter().flatten() {
                    for m in entry.methods().filter(|m| m.name.as_str() == name && (m.receiver == MethodReceiver::Class) == *side) {
                        let mut s = Scan::new(Some((owner.as_str(), *side, name.as_str())), Some(gems));
                        s.method(m);
                        calls.extend(s.calls);
                        consts.extend(s.consts);
                    }
                }
                changed = true;
            }
            if !changed {
                break;
            }
        }
        let blocks = blocks_passed(gems, &calls);
        Reached { classes: live_classes, methods: live_methods, blocks }
    }

    const GEMS: &str = "vendor/bundle/ruby/3.4.0/gems";

    /// real-blog with `gems` installed under `vendor/bundle` and locked as
    /// the app's dependencies, `edits` applied, analyzed and lowered as
    /// the Spinel emit sees it.
    fn unshaken_spinel_app(gems: &[(&str, &[&str])], files: &[(&str, &str)], edits: &[(&str, &str, &str)]) -> App {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "roundhouse-gem-shake-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        copy_tree(crate::fixtures::real_blog(), &dir);
        let specs: String = gems
            .iter()
            .map(|(gem, deps)| format!("    {gem}\n{}", deps.iter().map(|d| format!("      {d}\n")).collect::<String>()))
            .collect();
        edit(&dir, "Gemfile.lock", "    debug (1.11.1)\n", &format!("{specs}    debug (1.11.1)\n"));
        let roots: String = gems
            .iter()
            .filter(|(gem, _)| !gems.iter().any(|(_, deps)| deps.contains(&gem.split(' ').next().unwrap())))
            .map(|(gem, _)| format!("  {}\n", gem.split(' ').next().unwrap()))
            .collect();
        edit(&dir, "Gemfile.lock", "DEPENDENCIES\n", &format!("DEPENDENCIES\n{roots}"));
        write(&dir, ".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        for (path, content) in files {
            write(&dir, &format!("{GEMS}/{path}"), content);
        }
        for (path, find, replace) in edits {
            edit(&dir, path, find, replace);
        }
        let (app, _) = crate::ingest::prism::scope(|| crate::ingest::ingest_app(&dir));
        let app = app.expect("ingest the gem fixture");
        let _ = std::fs::remove_dir_all(&dir);
        app
    }

    fn spinel_app(gems: &[(&str, &[&str])], files: &[(&str, &str)], edits: &[(&str, &str, &str)]) -> App {
        let mut app = unshaken_spinel_app(gems, files, edits);
        crate::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
        app
    }

    fn copy_tree(src: &Path, dst: &Path) {
        if src.is_dir() {
            std::fs::create_dir_all(dst).unwrap();
            for entry in std::fs::read_dir(src).unwrap().flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if ["tmp", "log", "storage", "node_modules", ".git"].contains(&name.as_ref()) || name.starts_with(".bundle") {
                    continue;
                }
                copy_tree(&entry.path(), &dst.join(entry.file_name()));
            }
        } else {
            std::fs::copy(src, dst).unwrap();
        }
    }

    fn write(dir: &Path, path: &str, content: &str) {
        let full: PathBuf = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }

    fn edit(dir: &Path, path: &str, find: &str, replace: &str) {
        let full = dir.join(path);
        let text = std::fs::read_to_string(&full).unwrap();
        // Not the anchor as written: the generated lock takes the newest `debug`, so `debug (1.11.1)` reads as its own.
        let held = text.lines().find(|l| l.starts_with("    debug (") && l.ends_with(')')).map(|l| format!("{l}\n"));
        let (find, replace) = match held {
            Some(held) if path.ends_with("Gemfile.lock") => {
                (find.replace("    debug (1.11.1)\n", &held), replace.replace("    debug (1.11.1)\n", &held))
            }
            _ => (find.to_string(), replace.to_string()),
        };
        assert_eq!(text.matches(find.as_str()).count(), 1, "{find:?} in {path}");
        std::fs::write(full, text.replacen(find.as_str(), &replace, 1)).unwrap();
    }

    fn reached(app: &App) -> Reached {
        let gems = Gems::of(app).expect("the app compiles a gem from source");
        let reached = gems.reach(app);
        assert_eq!(reached, reference(&gems, app), "the worklist and the fixpoint disagree");
        reached
    }

    /// A send whose name a block takes from a list (a gem constant's, `select`ed; an app's literal) and one on a value
    /// of builtin classes only: neither reaches every method of every reached class (lobsters' FullTextSearch, its
    /// FlaggedCommenters' `length[:dur].send(…)`, mission_control's JobsRelation), which kept parslet's `Parslet.exp`
    /// and through it the `Transform` whose `Context` Spinel refuses.
    #[test]
    fn a_name_a_list_holds_reaches_only_the_list_s_methods() {
        let app = spinel_app(
            &[("kit (1.0)", &[])],
            &[
                ("kit-1.0/lib/kit.rb", "require \"kit/table\"\nrequire \"kit/hidden\"\nrequire \"kit/deep\"\n"),
                (
                    "kit-1.0/lib/kit/table.rb",
                    "module Kit\n  class Table\n    FILTERS = %i[size label]\n\n    def filters\n      @filters ||= FILTERS.select { |f| f }\n    end\n\n    def same?(other)\n      filters.all? { |property| other.public_send(property) }\n    end\n  end\nend\n",
                ),
                ("kit-1.0/lib/kit/hidden.rb", "module Kit\n  class Hidden\n    def secret\n      Kit::Deep.new\n    end\n  end\nend\n"),
                ("kit-1.0/lib/kit/deep.rb", "module Kit\n  class Deep\n  end\nend\n"),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def checked(other)\n    Kit::Hidden\n    Kit::Table.new.same?(other)\n  end\n\n  def columns\n    [:title, :body].map { |c| public_send(c) }\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        assert!(reached.methods.contains(&("Kit::Table".to_string(), false, "same?".to_string())));
        assert!(reached.classes.contains("Kit::Hidden"));
        assert!(!reached.methods.contains(&("Kit::Hidden".to_string(), false, "secret".to_string())), "a name the list does not hold: {:?}", reached.methods);
    }

    /// A constant's initializer runs in its class body, where a receiverless call is the class method; two memos that
    /// store each other are read to a bound, not until the stack runs out.
    #[test]
    fn a_constant_initializer_reads_class_side_and_cyclic_memos_stop() {
        let reach_from = |table: &str, made: &str| {
            let app = spinel_app(
                &[("kit (1.0)", &[])],
                &[
                    ("kit-1.0/lib/kit.rb", "require \"kit/table\"\nrequire \"kit/hidden\"\n"),
                    ("kit-1.0/lib/kit/table.rb", table),
                    ("kit-1.0/lib/kit/hidden.rb", "module Kit\n  class Hidden\n    def secret\n      1\n    end\n  end\nend\n"),
                ],
                &[(
                    "app/models/article.rb",
                    "class Article < ApplicationRecord\n",
                    &format!("class Article < ApplicationRecord\n  def checked(other)\n    Kit::Hidden\n    {made}.new.same?(other)\n  end\n\n"),
                )],
            );
            reached(&app).methods.contains(&method("Kit::Hidden", false, "secret"))
        };
        let reach = |table: &str| reach_from(table, "Kit::Table");
        assert!(reach(
            "module Kit\n  class Table\n    def self.names = [:secret]\n    def names = [:size]\n    NAMES = names\n\n    def same?(other)\n      NAMES.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        // A class-side memo a class-body write already set.
        assert!(reach_from(
            "module Kit\n  class Table\n    @filters = [:secret]\n\n    def self.filters\n      @filters ||= [:size]\n    end\n\n    def self.check(other)\n      filters.all? { |n| other.public_send(n) }\n    end\n\n    def same?(other) = true\n  end\nend\n",
            "Kit::Table.check(other) && Kit::Table",
        ));
        // A constant whose later initializer names itself is read to a bound.
        assert!(reach(
            "module Kit\n  class Table\n    NAMES = [:secret]\n    NAMES = NAMES.freeze\n\n    def same?(other)\n      NAMES.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        // A constant changed through a local holding it is not its written value alone.
        assert!(reach(
            "module Kit\n  class Table\n    NAMES = [:size]\n\n    def self.add\n      list = NAMES\n      list << :secret\n    end\n\n    def same?(other)\n      NAMES.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        // ...or through an ivar a parent's method set to it.
        assert!(reach(
            "module Kit\n  class Base\n    def initialize\n      @names = Table::NAMES\n    end\n  end\n\n  class Table < Base\n    NAMES = [:size]\n\n    def add\n      @names.push(:secret)\n    end\n\n    def same?(other)\n      NAMES.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        // ...or through an ivar another method set to it.
        assert!(reach(
            "module Kit\n  class Table\n    NAMES = [:size]\n\n    def initialize\n      @names = NAMES\n    end\n\n    def add\n      @names.push(:secret)\n    end\n\n    def same?(other)\n      NAMES.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        // A parent's write of the memo reads its constant in the parent.
        assert!(reach(
            "module Kit\n  class Base\n    FILTERS = [:secret]\n\n    def initialize\n      @filters = FILTERS\n    end\n  end\n\n  class Table < Base\n    FILTERS = [:size]\n\n    def filters\n      @filters ||= [:size]\n    end\n\n    def same?(other)\n      filters.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        // A memo's existing value a parent's write stored, and a list a subclass's override answers.
        assert!(reach(
            "module Kit\n  class Base\n    def initialize\n      @filters = [:secret]\n    end\n  end\n\n  class Table < Base\n    def filters\n      @filters ||= [:size]\n    end\n\n    def same?(other)\n      filters.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
        assert!(reach_from(
            "module Kit\n  class Table\n    def filters = picked\n    def picked = [:size]\n\n    def same?(other)\n      filters.all? { |n| other.public_send(n) }\n    end\n  end\n\n  class Wide < Table\n    def picked = [:secret]\n  end\nend\n",
            "Kit::Wide",
        ));
        assert!(reach(
            "module Kit\n  class Table\n    def filters\n      @filters ||= (@fallback ||= [:size])\n    end\n\n    def fallback\n      @fallback ||= (@filters ||= [:secret])\n    end\n\n    def same?(other)\n      filters.all? { |n| other.public_send(n) }\n    end\n  end\nend\n",
        ));
    }

    fn method(owner: &str, class_side: bool, name: &str) -> MethodKey {
        (owner.to_string(), class_side, name.to_string())
    }

    /// A gem class the app names only as a string it constantizes is reached (the app names
    /// another of the gem's classes, so the gem compiles from source). On a target that
    /// refuses `constantize`, the in-place lowering replaces the call and its name, so the
    /// unreached gem code is read before it: an error in the class stays an error.
    #[test]
    fn a_constantized_gem_class_stays_reached_across_the_in_place_lowering() {
        let mut app = spinel_app(
            &[("notify (1.0)", &[])],
            &[
                ("notify-1.0/lib/notify.rb", "require \"notify/clock\"\nrequire \"notify/mailer\"\n"),
                ("notify-1.0/lib/notify/clock.rb", "module Notify\n  class Clock\n    def self.stamp(text)\n      text + \"!\"\n    end\n  end\nend\n"),
                ("notify-1.0/lib/notify/mailer.rb", "module Notify\n  class Mailer\n    def self.deliver(text)\n      text.upcase\n    end\n  end\nend\n"),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def stamped\n    Notify::Clock.stamp(title)\n  end\n\n  def notified\n    \"Notify::Mailer\".constantize.deliver(title)\n  end\n\n",
            )],
        );
        assert!(reached(&app).classes.contains("Notify::Mailer"));
        let deliver = app
            .library_classes
            .iter()
            .find(|c| c.name.0.as_str() == "Notify::Mailer")
            .and_then(|c| c.methods().find(|m| m.name.as_str() == "deliver"))
            .expect("the gem's mailer")
            .body
            .span;
        let error = || vec![crate::diagnostic::Diagnostic::unsupported(deliver, None, "probe", "an error in the gem's mailer")];

        let target = BuildTarget::Rust;
        assert!(crate::lower::constantize::applies(&app, target));
        let before = UnreachedGemCode::of(&app).expect("the app compiles a gem from source");
        crate::emit::diagnostics::scope(|| crate::lower::constantize::lower_in_place(&mut app, target));

        // What the rewritten app reaches no longer holds the mailer, so its error would be a note.
        assert!(!reached(&app).classes.contains("Notify::Mailer"));
        let mut after = error();
        demote_unreached_gem_errors(&app, &mut after);
        assert_eq!(after[0].severity, crate::diagnostic::Severity::Info);
        // Read before the lowering, it stays an error.
        let mut kept = error();
        before.demote(&mut kept);
        assert_eq!(kept[0].severity, crate::diagnostic::Severity::Error);
    }

    /// `tests/support/auto_source_gem.rs`'s gems: a class only an unreached
    /// method builds, and writers reached by a name built at run time.
    #[test]
    fn the_worklist_reaches_what_the_fixpoint_did_in_the_auto_source_gem() {
        let app = spinel_app(
            &[("exclaim (0.1)", &[]), ("greetings (1.0)", &["exclaim"])],
            &[
                ("greetings-1.0/lib/greetings.rb", "require \"exclaim\"\nrequire \"greetings/formatter\"\nrequire \"greetings/bindings\"\nrequire \"greetings/card\"\n"),
                ("greetings-1.0/lib/greetings/formatter.rb", "module Greetings\n  class Formatter\n    def self.shout(text)\n      Exclaim.mark(text.upcase)\n    end\n\n    def self.bound(values)\n      Bindings.new(values)\n    end\n  end\nend\n"),
                ("greetings-1.0/lib/greetings/bindings.rb", "module Greetings\n  class Bindings\n    def initialize(values)\n      values.each do |key, value|\n        singleton_class.send(:define_method, key) { value }\n      end\n    end\n  end\nend\n"),
                ("greetings-1.0/lib/greetings/card.rb", "module Greetings\n  class Panel\n    attr_accessor :width\n\n    def initialize(options)\n      options.each { |key, value| send(key.to_s + \"=\", value) }\n    end\n  end\n\n  class Card < Panel\n    protected\n\n    def width=(value)\n      @width = value.to_i * 2\n    end\n  end\nend\n"),
                ("exclaim-0.1/lib/exclaim.rb", "module Exclaim\n  def self.mark(text)\n    text + \"!\"\n  end\nend\n"),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def shouted_title\n    Greetings::Formatter.shout(title)\n  end\n\n  def card_width\n    Greetings::Card.new({ width: \"7\" }).width\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        assert!(reached.methods.contains(&method("Greetings::Formatter", true, "shout")), "{reached:#?}");
        assert!(reached.methods.contains(&method("Exclaim", true, "mark")), "{reached:#?}");
        assert!(reached.methods.contains(&method("Greetings::Card", false, "width=")), "{reached:#?}");
        assert!(!reached.methods.contains(&method("Greetings::Formatter", true, "bound")), "{reached:#?}");
        assert!(!reached.classes.contains("Greetings::Bindings"), "{reached:#?}");
    }

    #[test]
    fn a_method_only_described_is_not_called() {
        let app = |body: &str| {
            spinel_app(
                &[("noted (1.0)", &[])],
                &[(
                    "noted-1.0/lib/noted.rb",
                    &format!(
                        "module Noted\n  module Utils\n    def self.about(found)\n      {body}\n    end\n  end\n\n  class Bag\n    def note(key)\n      Utils.about(method(key))\n    end\n\n    def spare\n      1\n    end\n  end\nend\n"
                    ),
                )],
                &[(
                    "app/models/article.rb",
                    "class Article < ApplicationRecord\n",
                    "class Article < ApplicationRecord\n  def noted(key)\n    Noted::Bag.new.note(key)\n  end\n\n",
                )],
            )
        };
        let spare = method("Noted::Bag", false, "spare");
        assert!(!reached(&app("found.source_location ? found.name.to_s : found.owner.to_s")).methods.contains(&spare));
        assert!(reached(&app("found.owner ? found.call : 0")).methods.contains(&spare));
    }

    /// Dispatch through an included module, `super`, `method(:name)`,
    /// `send(:name)` and a receiver of unknown type, which reaches a name
    /// on the reached classes only, including the ones reached after it.
    #[test]
    fn the_worklist_reaches_what_the_fixpoint_did_through_modules_super_and_untyped_receivers() {
        let app = spinel_app(
            &[("tally (1.0)", &[])],
            &[
                ("tally-1.0/lib/tally.rb", "require \"tally/counting\"\nrequire \"tally/base\"\nrequire \"tally/meter\"\nrequire \"tally/spare\"\nrequire \"tally/dial\"\n"),
                // Named only two calls deep in the gem, so reached after the app's calls were answered.
                ("tally-1.0/lib/tally/dial.rb", "module Tally\n  class Dial\n    def turn=(value)\n      value\n    end\n  end\n\n  class Knob < Dial\n    def turn=(value)\n      value * 2\n    end\n\n    def spin=(value)\n      value\n    end\n\n    def reading\n      3\n    end\n  end\n\n  class Heavy < Base\n    def self.build(value)\n      value\n    end\n  end\nend\n"),
                ("tally-1.0/lib/tally/counting.rb", "module Tally\n  module Counting\n    def count_up(n)\n      step(n) + 1\n    end\n\n    def step(n)\n      n\n    end\n\n    def count_down(n)\n      n - 1\n    end\n  end\nend\n"),
                ("tally-1.0/lib/tally/base.rb", "module Tally\n  class Base\n    include Counting\n\n    def self.build(value)\n      new.measure(value)\n    end\n\n    def measure(value)\n      value.to_s\n    end\n\n    def label\n      \"base\"\n    end\n  end\nend\n"),
                ("tally-1.0/lib/tally/meter.rb", "module Tally\n  class Meter < Base\n    def measure(value)\n      super + label\n    end\n\n    def label\n      tag = method(:suffix)\n      tag.call + send(:prefix)\n    end\n\n    def suffix\n      \"m\"\n    end\n\n    def prefix\n      \"p\"\n    end\n\n    def readings(items)\n      items.map { |item| item.reading }\n    end\n\n    def reading\n      1\n    end\n\n    def kinds\n      spare_kinds\n    end\n\n    def spare_kinds\n      [Knob, Heavy]\n    end\n  end\nend\n"),
                ("tally-1.0/lib/tally/spare.rb", "module Tally\n  class Spare\n    def reading\n      2\n    end\n  end\nend\n"),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def tally\n    Tally::Meter.build(title)\n  end\n\n  def counted\n    Tally::Meter.new.count_up(2)\n  end\n\n  def readings(items)\n    Tally::Meter.new.readings(items)\n  end\n\n  def kinds\n    Tally::Meter.new.kinds\n  end\n\n  def first_reading(items)\n    items.first.reading\n  end\n\n  def built(kind)\n    kind.build(1)\n  end\n\n  def down\n    [1, 2].count_down(1)\n  end\n\n  def tune(name)\n    Tally::Dial.new.send(name.to_s + \"=\", 1)\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        for (owner, class_side, name) in [
            ("Tally::Knob", false, "reading"),
            ("Tally::Knob", false, "turn="),
            ("Tally::Knob", false, "spin="),
            ("Tally::Heavy", true, "build"),
            ("Tally::Base", true, "build"),
            ("Tally::Meter", false, "measure"),
            ("Tally::Base", false, "measure"),
            ("Tally::Meter", false, "suffix"),
            ("Tally::Meter", false, "prefix"),
            ("Tally::Counting", false, "count_up"),
            ("Tally::Counting", false, "step"),
        ] {
            assert!(reached.methods.contains(&method(owner, class_side, name)), "{owner} {name}: {reached:#?}");
        }
        // Not reached from `[1, 2].count_down(1)`: an Array's methods are its own.
        assert!(!reached.methods.contains(&method("Tally::Counting", false, "count_down")), "{reached:#?}");
        assert!(!reached.classes.contains("Tally::Spare"), "{reached:#?}");
    }

    /// A class's prepended modules answer its instance methods ahead of it, the first argument of one `prepend`
    /// first and each module's own includes after it; they answer none of its class methods; and `super` from the
    /// class's own method goes on to its parent, past the class.
    #[test]
    fn prepended_modules_answer_in_ruby_s_lookup_order() {
        let app = spinel_app(
            &[("chime (1.0)", &[])],
            &[
                ("chime-1.0/lib/chime.rb", "require \"chime/bell\"\n"),
                ("chime-1.0/lib/chime/bell.rb", "module Chime\n  class Root\n    def greet\n      \"root\"\n    end\n  end\n\n  module Hush\n    def hum\n      \"hm\"\n    end\n  end\n\n  module Loud\n    include Hush\n\n    def tone\n      \"loud\"\n    end\n\n    def self.setting\n      \"loud\"\n    end\n  end\n\n  module Soft\n    def tone\n      \"soft\"\n    end\n  end\n\n  class Bell < Root\n    def greet\n      super + \"bell\"\n    end\n\n    def self.setting\n      \"bell\"\n    end\n  end\nend\n\nChime::Bell.prepend(Chime::Loud, Chime::Soft)\n"),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def chime\n    bell = Chime::Bell.new\n    [bell.tone, bell.hum, bell.greet, Chime::Bell.setting]\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        for (owner, class_side, name) in [
            ("Chime::Loud", false, "tone"),
            ("Chime::Hush", false, "hum"),
            ("Chime::Bell", false, "greet"),
            ("Chime::Root", false, "greet"),
            ("Chime::Bell", true, "setting"),
        ] {
            assert!(reached.methods.contains(&method(owner, class_side, name)), "{owner} {name}: {reached:#?}");
        }
        for (owner, class_side, name) in [("Chime::Soft", false, "tone"), ("Chime::Loud", true, "setting")] {
            assert!(!reached.methods.contains(&method(owner, class_side, name)), "{owner} {name}: {reached:#?}");
        }
    }

    #[test]
    fn an_assignment_reaches_the_writer_and_reader_it_calls() {
        let app = spinel_app(
            &[("slots (1.0)", &[])],
            &[(
                "slots-1.0/lib/slots.rb",
                "module Slots\n  class Key\n    def initialize(held)\n      @held = held\n      self[:kid] ||= 1\n      self.uses += 1\n      self.first, self.last = 1, 2\n    end\n\n    def [](name)\n      @held[name]\n    end\n\n    def []=(name, value)\n      @held[name] = value\n    end\n\n    def uses\n      @uses || 0\n    end\n\n    def uses=(n)\n      @uses = n\n    end\n\n    def first=(n)\n      @first = n\n    end\n\n    def last=(n)\n      @last = n\n    end\n\n    def spare=(n)\n      @spare = n\n    end\n  end\nend\n",
            )],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def slot\n    Slots::Key.new({})\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        for name in ["[]", "[]=", "uses", "uses=", "first=", "last="] {
            assert!(reached.methods.contains(&method("Slots::Key", false, name)), "{name}: {reached:#?}");
        }
        assert!(!reached.methods.contains(&method("Slots::Key", false, "spare=")), "{reached:#?}");
    }

    #[test]
    fn a_class_that_registers_itself_is_reached_with_what_it_registers_with() {
        let app = spinel_app(
            &[("signs (1.0)", &[])],
            &[(
                "signs-1.0/lib/signs.rb",
                "module Signs\n  def self.add(one)\n    (@all ||= []) << one\n  end\n\n  def self.all\n    @all\n  end\n\n  class Base\n    def self.register(one)\n      Signs.add(one)\n    end\n  end\n\n  class Other\n    def self.register(one)\n      one\n    end\n  end\n\n  class Hmac < Base\n    def sign\n      1\n    end\n    register(new)\n  end\n\n  class Rsa\n    def sign\n      2\n    end\n    [1, 2].each do |n|\n      Signs.add(self)\n    end\n  end\n\n  class Plain < Base\n    def sign\n      3\n    end\n  end\n\n  class Far < Other\n    def sign\n      4\n    end\n    register(new)\n  end\nend\n",
            )],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def signs\n    Signs::Base\n    Signs.all.map { |one| one.sign }\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        for name in ["Signs::Hmac", "Signs::Rsa"] {
            assert!(reached.methods.contains(&method(name, false, "sign")), "{name}: {reached:#?}");
        }
        for name in ["Signs::Plain", "Signs::Far"] {
            assert!(!reached.classes.contains(name), "{name}: {reached:#?}");
        }
    }

    #[test]
    fn included_module_prepend_answers_before_module_in_lookup_order() {
        let app = spinel_app(
            &[("vcheck (1.0)", &[])],
            &[
                ("vcheck-1.0/lib/vcheck.rb", "require \"vcheck/validator\"\n"),
                (
                    "vcheck-1.0/lib/vcheck/validator.rb",
                    "module Vcheck\n  module RejectCheck\n    def validate_each(record, attr, val)\n      record.errors.add(attr, :invalid)\n    end\n  end\n\n  module IncludedCheck\n    prepend RejectCheck\n    def validate_each(record, attr, val)\n      nil\n    end\n  end\n\n  class FooValidator < ActiveModel::EachValidator\n    include IncludedCheck\n  end\nend\n",
                ),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  validates_with Vcheck::FooValidator, attributes: [:title]\n\n",
            )],
        );
        let reached = reached(&app);
        assert!(
            reached.methods.contains(&method("Vcheck::RejectCheck", false, "validate_each")),
            "expected prepended validate_each on included module to be reached: {reached:#?}"
        );
    }

    #[test]
    fn expanded_validates_with_fileless_body_not_shadowed_by_unrouted_gem_controller() {
        let mut app = unshaken_spinel_app(
            &[("vcheck (1.0)", &[])],
            &[
                ("vcheck-1.0/lib/vcheck.rb", "require \"vcheck/engine\"\nrequire \"vcheck/validator\"\n"),
                ("vcheck-1.0/lib/vcheck/engine.rb", "module Vcheck\n  class Engine < ::Rails::Engine\n  end\nend\n"),
                (
                    "vcheck-1.0/lib/vcheck/validator.rb",
                    "module Vcheck\n  class DeadHelper\n    def self.ping\n      :dead\n    end\n  end\n\n  class FooValidator < ActiveModel::EachValidator\n    def validate_each(record, attr, val)\n      record.errors.add(attr, :invalid) if val.blank?\n    end\n  end\nend\n",
                ),
                (
                    "vcheck-1.0/app/controllers/vcheck/unused_controller.rb",
                    "module Vcheck\n  class UnusedController < ActionController::Base\n    delegate :ping, to: :dead_helper\n\n    def show\n      render plain: \"unused\"\n    end\n\n    private\n\n    def dead_helper\n      Vcheck::DeadHelper\n    end\n  end\nend\n",
                ),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  validates_with Vcheck::FooValidator, attributes: [:title]\n\n",
            )],
        );
        // Simulate a fileless (`FileId(0)`) synthesized action on the unrouted gem controller
        // whose byte range overlaps the `<validates_with>` method expanded on `Article`.
        let synth_span = crate::span::Span { file: FileId(0), start: 1, end: 500 };
        let ctrl = app
            .controllers
            .iter_mut()
            .find(|c| c.name.0.as_str() == "Vcheck::UnusedController")
            .expect("Vcheck::UnusedController must exist in unshaken fixture");
        let dead_call = crate::expr::Expr::new(
            synth_span,
            ExprNode::Send {
                recv: Some(crate::expr::Expr::new(
                    synth_span,
                    ExprNode::Const { path: vec![crate::ident::Symbol::from("Vcheck"), crate::ident::Symbol::from("DeadHelper")] },
                )),
                method: crate::ident::Symbol::from("ping"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let mut template = ctrl
            .body
            .iter()
            .find(|item| matches!(item, crate::dialect::ControllerBodyItem::Action { .. }))
            .expect("UnusedController has show action")
            .clone();
        if let crate::dialect::ControllerBodyItem::Action { action, .. } = &mut template {
            action.name = crate::ident::Symbol::from("synthesized_preview");
            action.name_span = synth_span;
            action.body = dead_call;
        }
        ctrl.body.push(template);
        // Expand `validates_with` before shaking, matching `session::analyze_and_lower_for`.
        let diags = crate::ingest::validates_with::expand(&mut app, crate::build_target::BuildTarget::Ruby);
        assert!(diags.is_empty(), "unexpected validates_with diags: {diags:#?}");
        let reached = reached(&app);
        assert!(
            reached.classes.contains("Vcheck::FooValidator"),
            "expected source-gem validator reached via fileless validates_with method: {reached:#?}"
        );
        assert!(
            reached.methods.contains(&method("Vcheck::FooValidator", false, "validate_each")),
            "expected validate_each kept on reached validator: {reached:#?}"
        );
        assert!(
            !reached.classes.contains("Vcheck::DeadHelper"),
            "unrouted gem controller's fileless action must still stay dead: {reached:#?}"
        );
    }

    /// A call by a name built at run time reaches only the methods that name can be: one its
    /// argument's literal pieces spell, one a method of `self` returns, one the callers pass for
    /// the parameter it is (devise's `send_devise_notification(notification)`), not every method
    /// of every class. A class method may be a module's the class `extend`s (Warden's hooks).
    #[test]
    fn a_built_name_reaches_what_it_can_spell_and_a_class_reaches_what_it_extends() {
        let app = spinel_app(
            &[("notify (1.0)", &[])],
            &[
                ("notify-1.0/lib/notify.rb", "require \"notify/mailer\"\nrequire \"notify/sender\"\nrequire \"notify/hooks\"\nrequire \"notify/manager\"\n"),
                ("notify-1.0/lib/notify/mailer.rb", "module Notify\n  class Mailer\n    def welcome\n      \"w\"\n    end\n\n    def goodbye\n      \"g\"\n    end\n\n    def user_path\n      \"/u\"\n    end\n\n    def admin_path\n      \"/a\"\n    end\n\n    def user_home\n      \"h\"\n    end\n\n    def alpha\n      \"a\"\n    end\n\n    def beta\n      \"b\"\n    end\n  end\n\n  class Echo\n    def hello\n      \"hi\"\n    end\n  end\n\n  class Box\n    def gamma\n      \"g\"\n    end\n  end\nend\n"),
                ("notify-1.0/lib/notify/sender.rb", "module Notify\n  class Sender\n    def deliver(notification)\n      Mailer.new.send(notification)\n    end\n\n    def path_for(scope)\n      Mailer.new.send(\"#{scope}_path\")\n    end\n\n    def home\n      Mailer.new.send(home_name)\n    end\n\n    def home_name\n      :\"user_home\"\n    end\n\n    def picked(flag)\n      Mailer.new.send(pick(flag))\n    end\n\n    def pick(flag)\n      return :alpha if flag\n      :beta\n    end\n\n    def relay(notification)\n      Echo.new.send(notification)\n    end\n  end\n\n  class Forwarder\n    def forward(name, arg)\n      send(name, arg)\n    end\n\n    def chosen(sel)\n      Box.new.send(sel)\n    end\n  end\nend\n"),
                ("notify-1.0/lib/notify/hooks.rb", "module Notify\n  module Hooks\n    def on_boot\n      \"boot\"\n    end\n\n    def on_halt\n      \"halt\"\n    end\n  end\nend\n"),
                ("notify-1.0/lib/notify/manager.rb", "module Notify\n  class Manager\n    extend Hooks\n  end\nend\n"),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def notify\n    s = Notify::Sender.new\n    [s.deliver(:welcome), s.path_for(title), s.home, s.picked(title), [:hello].map(&s.method(:relay)), Notify::Forwarder.new.forward(:chosen, :gamma), Notify::Manager.on_boot]\n  end\n\n",
            )],
        );
        let reached = reached(&app);
        for (owner, class_side, name) in [
            ("Notify::Mailer", false, "welcome"),
            ("Notify::Mailer", false, "user_path"),
            ("Notify::Mailer", false, "admin_path"),
            ("Notify::Mailer", false, "user_home"),
            ("Notify::Hooks", false, "on_boot"),
            // A `return` before the tail: either name.
            ("Notify::Mailer", false, "alpha"),
            ("Notify::Mailer", false, "beta"),
            // Called through `method(:relay)`, with whatever the block yields: any name.
            ("Notify::Echo", false, "hello"),
            // A sink a parameter names, given the rest of the arguments: `forward(:chosen, :gamma)`.
            ("Notify::Forwarder", false, "chosen"),
            ("Notify::Box", false, "gamma"),
        ] {
            assert!(reached.methods.contains(&method(owner, class_side, name)), "{owner} {name}: {reached:#?}");
        }
        for (owner, class_side, name) in [("Notify::Mailer", false, "goodbye"), ("Notify::Hooks", false, "on_halt")] {
            assert!(!reached.methods.contains(&method(owner, class_side, name)), "{owner} {name}: {reached:#?}");
        }
    }

    #[test]
    fn const_mutated_index_tracks_direct_local_and_ivar_aliases() {
        let app = spinel_app(
            &[("mutgem (1.0)", &[])],
            &[
                ("mutgem-1.0/lib/mutgem.rb", "require \"mutgem/registry\"\n"),
                (
                    "mutgem-1.0/lib/mutgem/registry.rb",
                    "module Mutgem\n  class Registry\n    DIRECT = [:a]\n    LOCAL_ALIAS = [:b]\n    CHAIN_LOCAL_ALIAS = [:h]\n    PARAM_DEFAULT_MUT = [:i]\n    PARAM_DEFAULT_ALIAS = [:j]\n    OR_ASSIGN_IVAR = [:k]\n    LOCAL_TO_IVAR = [:l]\n    LOCAL_TO_CVAR = [:m]\n    IVAR_TO_LOCAL = [:n]\n    CVAR_TO_LOCAL = [:o]\n    LAMBDA_DEFAULT_ALIAS = [:p]\n    IVAR_ALIAS = [:c]\n    CVAR_ALIAS = [:g]\n    SCOPED_UNKNOWN = [:d]\n    LEAK_CHECK = [:e]\n    IMMUTABLE = [:f]\n\n    @shared = IVAR_ALIAS\n\n    def mutate_direct\n      DIRECT << :x\n    end\n\n    def mutate_local\n      copy = LOCAL_ALIAS\n      copy.push(:x)\n    end\n\n    def mutate_chained_local\n      copy = CHAIN_LOCAL_ALIAS\n      other = copy\n      other.push(:x)\n    end\n\n    def mutate_param_default(x = (PARAM_DEFAULT_MUT << :x))\n      x\n    end\n\n    def mutate_param_alias(x = PARAM_DEFAULT_ALIAS)\n      x << :x\n    end\n\n    def mutate_or_assign_ivar\n      @or_shared ||= OR_ASSIGN_IVAR\n      @or_shared.push(:x)\n    end\n\n    def mutate_local_to_ivar\n      x = LOCAL_TO_IVAR\n      @copied_ivar = x\n      @copied_ivar.push(:x)\n    end\n\n    def mutate_local_to_cvar\n      y = LOCAL_TO_CVAR\n      @@copied_cvar = y\n      @@copied_cvar.push(:x)\n    end\n\n    def setup_ivar_to_local\n      @src_ivar = IVAR_TO_LOCAL\n    end\n\n    def mutate_ivar_to_local\n      x = @src_ivar\n      x.push(:x)\n    end\n\n    def setup_cvar_to_local\n      @@src_cvar = CVAR_TO_LOCAL\n    end\n\n    def mutate_cvar_to_local\n      x = @@src_cvar\n      x.push(:x)\n    end\n\n    def mutate_lambda_default\n      fn = ->(x = LAMBDA_DEFAULT_ALIAS) { x.push(:x) }\n      fn.call\n    end\n\n    def mutate_ivar\n      @shared << :x\n    end\n\n    def alias_cvar\n      @@cvar_shared = CVAR_ALIAS\n    end\n\n    def mutate_cvar\n      @@cvar_shared << :x\n    end\n\n    def run_all(target)\n      IMMUTABLE.each { |m| target.send(m) }\n    end\n  end\n\n  class Other\n    def touch_unrelated\n      @only_in_unknown << :x\n    end\n  end\n\n  class Target\n    def f\n      \"ok\"\n    end\n\n    def unused\n      \"no\"\n    end\n  end\nend\n",
                ),
            ],
            &[(
                "app/models/article.rb",
                "class Article < ApplicationRecord\n",
                "class Article < ApplicationRecord\n  def run\n    r = Mutgem::Registry.new\n    r.mutate_direct\n    r.mutate_local\n    r.mutate_chained_local\n    r.mutate_param_default\n    r.mutate_param_alias\n    r.mutate_or_assign_ivar\n    r.mutate_local_to_ivar\n    r.mutate_local_to_cvar\n    r.setup_ivar_to_local\n    r.mutate_ivar_to_local\n    r.setup_cvar_to_local\n    r.mutate_cvar_to_local\n    r.mutate_lambda_default\n    r.mutate_ivar\n    r.alias_cvar\n    r.mutate_cvar\n    Mutgem::Other.new.touch_unrelated\n    r.run_all(Mutgem::Target.new)\n  end\n\n",
            )],
        );
        let gems = Gems::of(&app).expect("mutgem mounted");
        assert!(gems.const_mutated("DIRECT"), "direct constant mutation must be detected");
        assert!(gems.const_mutated("LOCAL_ALIAS"), "local alias mutation must be detected");
        assert!(gems.const_mutated("CHAIN_LOCAL_ALIAS"), "chained local-to-local alias mutation must be detected");
        assert!(gems.const_mutated("PARAM_DEFAULT_MUT"), "mutation in method parameter default must be detected");
        assert!(gems.const_mutated("PARAM_DEFAULT_ALIAS"), "mutation through constant-defaulted parameter must be detected");
        assert!(gems.const_mutated("OR_ASSIGN_IVAR"), "short-circuit ||= ivar alias mutation must be detected");
        assert!(gems.const_mutated("LOCAL_TO_IVAR"), "local-to-ivar copy alias mutation must be detected");
        assert!(gems.const_mutated("LOCAL_TO_CVAR"), "local-to-cvar copy alias mutation must be detected");
        assert!(gems.const_mutated("IVAR_TO_LOCAL"), "ivar-to-local copy alias mutation across methods must be detected");
        assert!(gems.const_mutated("CVAR_TO_LOCAL"), "cvar-to-local copy alias mutation across methods must be detected");
        assert!(gems.const_mutated("LAMBDA_DEFAULT_ALIAS"), "lambda optional-parameter default alias mutation must be detected");
        assert!(gems.const_mutated("IVAR_ALIAS"), "ivar alias mutation across body/method must be detected");
        assert!(gems.const_mutated("CVAR_ALIAS"), "class-variable alias mutation across methods must be detected");
        assert!(!gems.const_mutated("IMMUTABLE"), "unmutated constant must remain unmutated");
        assert!(!gems.const_mutated("SCOPED_UNKNOWN"), "unrelated constant must remain unmutated");
        let reached = gems.reach(&app);
        assert_eq!(reached, reference(&gems, &app), "indexed worklist must match reference oracle");
        assert!(reached.methods.contains(&method("Mutgem::Target", false, "f")));
        assert!(!reached.methods.contains(&method("Mutgem::Target", false, "unused")));
    }
}

/// The gem classes defined only in files whose program requires, at its top, a feature no gem of the lockfile, no
/// standard library and no framework part provides. Conservative: any sign the feature loads counts as provided.
fn unloadable_classes(app: &App, names: &HashSet<String>) -> HashSet<String> {
    let Some(lock) = app.gem_lock.as_ref() else { return HashSet::default() };
    let carried = |feature: &str| {
        // Not any file of the name: a require resolves against a load path, a gem's `lib/` (orm_adapter's own `adapters/mongoid.rb` is no `mongoid`).
        let tail = format!("/lib/{feature}.rb");
        app.sources.iter().any(|f| f.path.ends_with(&tail))
    };
    let provided = |feature: &str| {
        let root = feature.split('/').next().unwrap_or(feature);
        // Not the gem fate alone: it marks what is compiled from source, and Ruby ships more than it calls Stdlib (`forwardable`).
        let stdlib = |name: &str| {
            matches!(crate::gems::fate_of(name), crate::gems::GemFate::Stdlib) || crate::ingest::app::APP_REQUIRABLE_STDLIB.contains(&name)
        };
        // Not the gem name alone: a gem may provide a feature of another root (`concurrent-ruby`'s `concurrent`).
        let gem_named = lock.specs.iter().any(|(gem, _)| {
            let gem = gem.as_str();
            gem == root || gem.replace('-', "_") == root || gem.replace('-', "") == root || gem.starts_with(&format!("{root}-")) || gem.starts_with(&format!("{root}_"))
        });
        crate::gems::is_framework_feature(feature)
            || gem_named
            || stdlib(root)
            || stdlib(feature)
            || stdlib(&feature.replace('/', "-"))
            || carried(feature)
    };
    let missing: HashSet<String> = app
        .file_programs
        .iter()
        .filter(|p| {
            p.items.iter().any(|item| matches!(item, crate::app::ProgramItem::Require { feature, relative: false, .. } if !provided(feature)))
        })
        .map(|p| p.source.clone())
        .collect();
    if missing.is_empty() {
        return HashSet::default();
    }
    // Not one entry of a name: a class reopened in a file that loads exists, whatever another file of it requires.
    let mut by_name: HashMap<&str, bool> = HashMap::default();
    for c in app.library_classes.iter().filter(|c| names.contains(c.name.0.as_str())) {
        let files: Vec<&str> = std::iter::once(c.parent_span.file)
            .chain(c.methods().map(|m| m.body.span.file))
            .filter(|f| f.0 != 0)
            .filter_map(|f| app.source_path(f))
            .collect();
        let only_missing = !files.is_empty() && files.iter().all(|f| missing.contains(*f));
        by_name.entry(c.name.0.as_str()).and_modify(|all| *all &= only_missing).or_insert(only_missing);
    }
    by_name.into_iter().filter(|(_, all)| *all).map(|(name, _)| name.to_string()).collect()
}

/// Does `target`'s tree carry only the part of a gem compiled from source the program reaches? Spinel's does, and the
/// ruby family's where it compiles a gem too (`compiled_on_the_ruby_family`).
pub(crate) fn shakes_source_gems(app: &App, target: crate::build_target::BuildTarget) -> bool {
    target == crate::build_target::BuildTarget::Spinel
        || (matches!(target, crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby) && !compiled_on_the_ruby_family(app).is_empty())
}

/// The automatically sourced gems the ruby family compiles too: a gem that needs Rails' railties cannot load as
/// the real gem over the runtime, which is not Rails (Devise, responders), and a sourced gem one of them depends on
/// (Warden) comes with it, since the compiled gem calls its compiled classes.
pub(crate) fn compiled_on_the_ruby_family(app: &App) -> crate::det::HashSet<String> {
    let Some(lock) = app.gem_lock.as_ref() else { return Default::default() };
    let deps = |gem: &str| lock.spec_deps.get(gem).cloned().unwrap_or_default();
    // Not railties alone: a gem on Rails' view or model stack (simple_form's `require 'action_view'`) would load the
    // real framework beside the runtime's own `ActionView`/`ActiveModel`, which the emitted tree is instead.
    let needs_railties = |gem: &str| {
        let mut seen: crate::det::HashSet<String> = Default::default();
        let mut stack = vec![gem.to_string()];
        while let Some(g) = stack.pop() {
            if matches!(g.as_str(), "railties" | "actionpack" | "actionview" | "activemodel" | "activerecord" | "actionmailer" | "activejob" | "actiontext" | "activestorage") {
                return true;
            }
            if seen.insert(g.clone()) {
                stack.extend(deps(&g));
            }
        }
        false
    };
    // Nor its gemspec alone: a gem may require a framework it does not declare (view_component's `require "action_view"`,
    // with only activesupport in its dependencies), and the real gem would load the real framework too.
    let requires_the_framework = |gem: &str| {
        let Some(version) = lock.version_of(gem) else { return false };
        fn requires(items: &[crate::app::ProgramItem]) -> bool {
            items.iter().any(|item| match item {
                crate::app::ProgramItem::Require { feature, relative: false, .. } => crate::ingest::loads_active_support::is_whole_framework(feature)
                    || matches!(
                    feature.split('/').next(),
                    Some("rails" | "active_support" | "action_view" | "action_controller" | "action_dispatch" | "active_model" | "active_record" | "action_mailer" | "active_job" | "action_text" | "active_storage")
                ),
                crate::app::ProgramItem::Branch { then_items, else_items, .. } => requires(then_items) || requires(else_items),
                _ => false,
            })
        }
        app.file_programs.iter().filter(|p| crate::ingest::source_gems::file_of(&p.source, gem, version)).any(|p| requires(&p.items))
    };
    // Not one nothing names for its own sake (Campfire's unused kredis): it is there for a gem it depends on.
    let extends = |g: &str| app.auto_source_extenders.iter().any(|e| e == g);
    let framework: Vec<&String> = app.auto_source_gems.iter().filter(|g| needs_railties(g) || requires_the_framework(g)).collect();
    let mut kept: crate::det::HashSet<String> = framework.iter().filter(|g| !extends(g)).map(|g| g.to_string()).collect();
    let all_deps = |gems: Vec<String>| {
        let mut seen: crate::det::HashSet<String> = Default::default();
        let mut stack: Vec<String> = gems.iter().flat_map(|g| deps(g)).collect();
        while let Some(g) = stack.pop() {
            if seen.insert(g.clone()) {
                stack.extend(deps(&g));
            }
        }
        seen
    };
    let below = all_deps(kept.iter().cloned().collect());
    // Not a second copy of a gem a real one requires: resque's own redis-client is loaded beside a compiled one.
    let held = all_deps(app.auto_source_gems.iter().filter(|g| !kept.contains(*g) && !below.contains(*g) && !extends(g)).cloned().collect());
    loop {
        let more: Vec<String> = app
            .auto_source_gems
            .iter()
            .filter(|g| !kept.contains(*g))
            .filter(|g| {
                !held.contains(*g) && kept.iter().any(|k| deps(k).iter().any(|d| d == *g))
                    || framework.contains(g) && extends(g) && deps(g).iter().any(|d| kept.contains(d))
            })
            .cloned()
            .collect();
        if more.is_empty() {
            return kept;
        }
        kept.extend(more);
    }
}
