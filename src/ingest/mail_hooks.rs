//! ActionMailer's interceptors and observers:
//!
//! ```ruby
//! ActionMailer::Base.register_interceptor(SandboxInterceptor) if Rails.env.staging?
//! config.action_mailer.observers = %w[MailLog]
//! ```
//!
//! Mail calls `delivering_email(message)` on each interceptor before a mail is sent and `delivered_email(message)` on
//! each observer after. The runtime (`runtime/ruby/action_mailer_hooks.rb`) keeps them by name, since a class held as a
//! value has no type a closed-world compiler can call through, and each root mailer gets an `__intercept(name, mail)` and
//! an `__observe(name, mail)` that call the app's class of that name ([`expand`], on the Ruby family).
//!
//! WHERE A REGISTRATION IS READ. A statement of an initializer (the app's or an engine's), under any `if`, `unless` or
//! `case`; one inside `ActiveSupport.on_load(:action_mailer)`, `Rails.application.configure`, `to_prepare` or a carried
//! `after_initialize`; a mailer's class body; and any method or test body. `config.action_mailer.interceptors =` and
//! `observers =` are read through the lifted setting (`app::lift_read_framework_settings`), registered first as Rails'
//! railtie does when ActionMailer::Base loads.
//!
//! WHAT IS REFUSED. A registration that does not run would send a staging mail to a real address, so every one a source
//! writes ([`Sites`]) and nothing here read is an error, and so is one whose argument is not a class of the app by name
//! (an instance, a gem's class, a local).

use std::path::Path;

use ruby_prism::{Node, Visit};

use crate::app::App;
use crate::det::HashSet;
use crate::diagnostic::Diagnostic;
use crate::dialect::MethodReceiver;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::ingest::prism_api::PrismLocation;
use crate::span::{SourceFile, Span};
use crate::vfs::Vfs;

use super::util::{constant_id_str, constant_path_of, symbol_value};

const SINGULAR: &[&str] = &["register_interceptor", "register_observer", "unregister_interceptor", "unregister_observer"];
const PLURAL: &[&str] = &["register_interceptors", "register_observers", "unregister_interceptors", "unregister_observers"];
/// `config.action_mailer.<setting>` and the runtime method that registers its list.
const SETTINGS: &[(&str, &str)] = &[("interceptors", "__register_interceptors"), ("observers", "__register_observers")];
const CONSTRUCT: &str = "mail interceptor or observer";
const BASE: &str = "ActionMailer::Base";

/// What the app registers, and what of it could not be read.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MailHooks {
    pub interceptors: Vec<String>,
    pub observers: Vec<String>,
    /// Every registration read, for a target that runs none.
    pub sites: Vec<Span>,
    /// `deliver_now!` or `deliver_later!` is called, which the same runtime file answers.
    pub bang: bool,
    pub refusals: Vec<Diagnostic>,
}

impl MailHooks {
    pub fn is_empty(&self) -> bool {
        *self == MailHooks::default()
    }

    /// Whether the app needs `runtime/ruby/action_mailer_hooks.rb`.
    pub fn wanted(&self) -> bool {
        self.bang || !self.sites.is_empty() || !self.refusals.is_empty()
    }
}

fn hears(method: &crate::dialect::MethodDef) -> bool {
    matches!(method.name.as_str(), "delivering_email" | "delivered_email")
}

/// Whether a class answers what Mail calls on an interceptor or observer.
pub(super) fn hears_of_mail(class: &crate::dialect::LibraryClass) -> bool {
    class.methods().any(hears)
}

fn registers(method: &str) -> bool {
    SINGULAR.contains(&method) || PLURAL.contains(&method)
}

fn joined(path: &[Symbol]) -> String {
    path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")
}

fn refusal(span: Span, detail: impl Into<String>) -> Diagnostic {
    Diagnostic::unsupported(span, None, CONSTRUCT, detail)
}

/// Whether `e` is a registration on ActionMailer (`implicit`: or on the ActionMailer::Base or mailer `self` is).
fn is_registration(e: &Expr, implicit: bool, mailers: &HashSet<String>) -> bool {
    let ExprNode::Send { recv, method, block: None, .. } = &*e.node else { return false };
    registers(method.as_str())
        && match recv.as_ref().map(|r| &*r.node) {
            None | Some(ExprNode::SelfRef) => implicit,
            Some(ExprNode::Const { path }) => {
                let name = joined(path);
                name == BASE || mailers.contains(&name) || (name == "Mail" && SINGULAR.contains(&method.as_str()))
            }
            _ => false,
        }
}

/// Whether one statement assigns `config.action_mailer.interceptors` or `observers`, which the ledger asks.
pub(super) fn assigns_setting(node: &Node<'_>) -> bool {
    node.as_call_node().is_some_and(|call| {
        constant_id_str(&call.name()).strip_suffix('=').is_some_and(|name| Sites::setting(call.receiver(), name).is_some())
    })
}

/// Whether `e` only registers, whatever its conditions: a statement that can move to the boot program whole.
fn only_registers(e: &Expr, implicit: bool, mailers: &HashSet<String>) -> bool {
    let arm = |e: &Expr| is_nothing(e) || only_registers(e, implicit, mailers);
    match &*e.node {
        ExprNode::Seq { exprs } => !exprs.is_empty() && exprs.iter().all(|e| only_registers(e, implicit, mailers)),
        ExprNode::If { cond, then_branch, else_branch } => {
            stands_alone(cond) && arm(then_branch) && arm(else_branch) && !(is_nothing(then_branch) && is_nothing(else_branch))
        }
        _ => is_registration(e, implicit, mailers) && stands_alone(e),
    }
}

fn is_nothing(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Nil }) || matches!(&*e.node, ExprNode::Seq { exprs } if exprs.is_empty())
}

/// No local of the code around it is read, which a statement moved out of its block would lose.
fn stands_alone(e: &Expr) -> bool {
    let mut ok = !matches!(&*e.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
    e.node.for_each_child(&mut |c| ok &= stands_alone(c));
    ok
}

/// When a boot block's registrations run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum When {
    Here,
    Reloader,
    Prepare,
}

/// One initializer statement's registrations as boot statements: the statement itself, or what the block of an
/// `on_load(:action_mailer)`, a `configure` or a `to_prepare` registers. The offsets are those the ledger lists.
pub(super) fn boot_statement(node: &Node<'_>, file: &str) -> Option<(When, Vec<u32>, Vec<Expr>)> {
    let text = String::from_utf8_lossy(node.location().as_slice()).into_owned();
    if !text.contains("register_") {
        return None;
    }
    let none = HashSet::default();
    let read = |node: &Node<'_>, implicit: bool| {
        let (read, _) = super::prism::scope(|| super::survey::without_recording(|| super::expr::ingest_expr(node, file)));
        read.ok()
            .map(|mut e| {
                unwrap_load_hooks(&mut e, &none);
                e
            })
            .filter(|e| only_registers(e, implicit, &none))
    };
    let start = node.location().start_offset() as u32;
    if let Some(e) = read(node, false) {
        return Some((When::Here, vec![start], vec![e]));
    }
    let call = node.as_call_node()?;
    let body = call.block()?.as_block_node().filter(|b| b.parameters().is_none())?.body()?;
    let statements = super::util::flatten_statements(body);
    let receiver: String = String::from_utf8_lossy(call.receiver()?.location().as_slice()).chars().filter(|c| !c.is_whitespace()).collect();
    let receiver = receiver.trim_start_matches("::");
    let arguments: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let (when, on_load) = match (constant_id_str(&call.name()), receiver, arguments.as_slice()) {
        ("on_load", "ActiveSupport", [hook]) if symbol_value(hook).as_deref() == Some("action_mailer") => (When::Here, true),
        ("configure", "Rails.application", []) => (When::Here, false),
        ("to_prepare", "Rails.application.config" | "Rails.configuration", []) => (When::Prepare, false),
        ("to_prepare", "ActiveSupport::Reloader", []) => (When::Reloader, false),
        _ => return None,
    };
    let mut starts = Vec::new();
    let mut exprs = Vec::new();
    for stmt in &statements {
        if let Some(mut e) = read(stmt, on_load) {
            if on_load {
                on_base(&mut e);
            }
            starts.push(stmt.location().start_offset() as u32);
            exprs.push(e);
        }
    }
    if on_load {
        // The ledger lists the hook as one statement, which still holds what is not read here.
        starts = if exprs.len() == statements.len() { vec![start] } else { Vec::new() };
    }
    (!exprs.is_empty()).then_some((when, starts, exprs))
}

fn base(span: Span) -> Expr {
    let mut recv = Expr::new(span, ExprNode::Const { path: BASE.split("::").map(Symbol::from).collect() });
    recv.decisions |= crate::expr::GENERATED_CONST_REF;
    recv
}

/// The bare registrations of a block or body whose `self` is a mailer, sent to ActionMailer::Base.
fn on_base(e: &mut Expr) {
    let span = e.span;
    if let ExprNode::Send { recv, method, .. } = &mut *e.node
        && registers(method.as_str())
        && matches!(recv.as_ref().map(|r| &*r.node), None | Some(ExprNode::SelfRef))
    {
        *recv = Some(base(span));
    }
    e.node.for_each_child_mut(&mut on_base);
}

/// The app's classes, and the scope a registration's constant is read from.
struct Names<'a> {
    defined: &'a HashSet<String>,
    mailers: &'a HashSet<String>,
}

impl Names<'_> {
    /// The class an argument names, or why it names none.
    fn class_of(&self, arg: &Expr, owner: Option<&str>) -> Result<String, String> {
        let absent = |name: &str| format!("`{name}` is not a class the app defines, so the emitted program cannot call it");
        match &*arg.node {
            ExprNode::Const { path } => {
                let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
                let name = joined(path);
                let mut scope = owner.filter(|_| !rooted).unwrap_or("");
                loop {
                    let full = if scope.is_empty() { name.clone() } else { format!("{scope}::{name}") };
                    if self.defined.contains(&full) {
                        return Ok(full);
                    }
                    if scope.is_empty() {
                        return Err(absent(&name));
                    }
                    scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
                }
            }
            ExprNode::Lit { value: Literal::Str { value } } => self.named(value, absent),
            ExprNode::Lit { value: Literal::Sym { value } } => self.named(value.as_str(), absent),
            ExprNode::SelfRef if owner.is_some_and(|o| self.defined.contains(o)) => Ok(owner.unwrap_or_default().to_string()),
            _ => Err("only a class named in the source is carried, not an instance or a value computed at run time".into()),
        }
    }

    fn named(&self, text: &str, absent: impl Fn(&str) -> String) -> Result<String, String> {
        let name = crate::naming::camelize_path(text);
        let name = name.trim_start_matches("::").to_string();
        if self.defined.contains(&name) { Ok(name) } else { Err(absent(&name)) }
    }
}

fn string(span: Span, value: &str) -> Expr {
    Expr::new(span, ExprNode::Lit { value: Literal::Str { value: value.to_string() } })
}

/// The names of a `config.action_mailer.interceptors =` value, as a list of strings under the value's own conditions.
fn listed(e: &Expr, names: &Names<'_>, out: &mut Vec<String>) -> Result<Expr, String> {
    let list = |elements: Vec<Expr>| Expr::new(e.span, ExprNode::Array { elements, style: Default::default() });
    match &*e.node {
        ExprNode::Lit { value: Literal::Nil } => Ok(list(Vec::new())),
        ExprNode::Seq { exprs } if exprs.len() == 1 => listed(&exprs[0], names, out),
        ExprNode::If { cond, then_branch, else_branch } => Ok(Expr::new(
            e.span,
            ExprNode::If { cond: cond.clone(), then_branch: listed(then_branch, names, out)?, else_branch: listed(else_branch, names, out)? },
        )),
        ExprNode::Array { elements, .. } => {
            let mut kept = Vec::new();
            for element in elements.iter().filter(|e| !is_nothing(e)) {
                let name = names.class_of(element, None)?;
                kept.push(string(element.span, &name));
                out.push(name);
            }
            Ok(list(kept))
        }
        _ => {
            let name = names.class_of(e, None)?;
            out.push(name.clone());
            Ok(list(vec![string(e.span, &name)]))
        }
    }
}

fn add(list: &mut Vec<String>, name: String) {
    if !list.contains(&name) {
        list.push(name);
    }
}

/// Rewrites each registration in `e` to one `ActionMailer::Base.register_…(Class)` per class.
fn canonical(e: &mut Expr, owner: Option<&str>, implicit: bool, names: &Names<'_>, hooks: &mut MailHooks, seen: &mut HashSet<Span>) {
    if let ExprNode::Send { method, .. } = &*e.node
        && matches!(method.as_str(), "deliver_now!" | "deliver_later!")
    {
        hooks.bang = true;
    }
    if !is_registration(e, implicit, names.mailers) {
        e.node.for_each_child_mut(&mut |c| canonical(c, owner, implicit, names, hooks, seen));
        return;
    }
    let span = e.span;
    if !seen.insert(span) && e.decisions & crate::expr::GENERATED_CONST_REF != 0 {
        return;
    }
    let ExprNode::Send { method, args, .. } = &*e.node else { return };
    let plural = PLURAL.contains(&method.as_str());
    let single = method.as_str().trim_end_matches('s').to_string();
    let mut wanted: Vec<&Expr> = Vec::new();
    for arg in args {
        match &*arg.node {
            ExprNode::Array { elements, .. } if plural => wanted.extend(elements),
            _ => wanted.push(arg),
        }
    }
    if plural {
        wanted.retain(|a| !is_nothing(a));
    } else if wanted.len() != 1 {
        hooks.refusals.push(refusal(span, format!("`{method}` takes one class")));
        return;
    }
    let mut sends = Vec::new();
    for arg in wanted {
        let name = match names.class_of(arg, owner) {
            Ok(name) => name,
            Err(why) => {
                hooks.refusals.push(refusal(arg.span, format!("`{method}`: {why}")));
                return;
            }
        };
        let mut class = Expr::new(arg.span, ExprNode::Const { path: name.split("::").map(Symbol::from).collect() });
        class.decisions |= crate::expr::GENERATED_CONST_REF;
        let mut send = Expr::new(
            span,
            ExprNode::Send { recv: Some(base(span)), method: Symbol::from(single.as_str()), args: vec![class], block: None, parenthesized: true },
        );
        send.decisions |= crate::expr::GENERATED_CONST_REF;
        sends.push(send);
        add(if single.ends_with("observer") { &mut hooks.observers } else { &mut hooks.interceptors }, name);
    }
    hooks.sites.push(span);
    *e = match sends.len() {
        0 => Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
        1 => sends.remove(0),
        _ => Expr::new(span, ExprNode::Seq { exprs: sends }),
    };
}

/// `ActiveSupport.on_load(:action_mailer) { … }` of a replayed engine or `after_initialize` block, as what it registers.
fn unwrap_load_hooks(e: &mut Expr, mailers: &HashSet<String>) {
    let hook = match &*e.node {
        ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. }
            if method.as_str() == "on_load"
                && matches!(&*recv.node, ExprNode::Const { path } if joined(path) == "ActiveSupport")
                && matches!(args.as_slice(), [hook] if matches!(&*hook.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "action_mailer")) =>
        {
            match &*block.node {
                ExprNode::Lambda { params, body, .. } if params.is_empty() && only_registers(body, true, mailers) => Some(body.clone()),
                _ => None,
            }
        }
        _ => None,
    };
    if let Some(mut body) = hook {
        on_base(&mut body);
        *e = body;
        return;
    }
    e.node.for_each_child_mut(&mut |c| unwrap_load_hooks(c, mailers));
}

/// A registration as a source writes it.
struct Site {
    span: Span,
    /// `config.action_mailer.<setting> = <value>`: which, and the value when it is a plain assignment.
    setting: Option<(&'static str, Option<Expr>)>,
    /// Another spelling than a plain call or assignment, never read.
    odd: bool,
    /// Where it is written, for a file no pass registered: its span names none.
    at: String,
}

/// Every registration one file runs outside a method body.
struct Sites<'a> {
    file: &'a str,
    id: crate::span::FileId,
    text: &'a str,
    boot: bool,
    /// Inside `on_load(:action_mailer)` or a mailer's class body, where a bare registration is ActionMailer's.
    implicit: bool,
    mailers: &'a HashSet<String>,
    out: Vec<Site>,
    /// The first direct use of `ActionMailer::Base` as the file runs, which loads it.
    loads_base: Option<u32>,
    deferred: bool,
}

impl Sites<'_> {
    fn span(&self, node: &Node<'_>) -> Span {
        let at = node.location();
        Span { file: self.id, start: at.start_offset() as u32, end: at.end_offset() as u32 }
    }

    fn push(&mut self, node: &Node<'_>, setting: Option<(&'static str, Option<Expr>)>, odd: bool) {
        let span = self.span(node);
        let line = self.text[..span.start as usize].matches('\n').count() + 1;
        let at = if span.file.0 == 0 { format!(" ({}:{line})", self.file) } else { String::new() };
        self.out.push(Site { span, setting, odd, at });
    }

    /// The setting `config.action_mailer.<name>` names.
    fn setting(receiver: Option<Node<'_>>, name: &str) -> Option<&'static str> {
        let action_mailer = receiver?.as_call_node().is_some_and(|c| constant_id_str(&c.name()) == "action_mailer");
        SETTINGS.iter().map(|(s, _)| *s).find(|s| action_mailer && *s == name)
    }

    fn within(&mut self, implicit: bool, deferred: bool, visit: impl FnOnce(&mut Self)) {
        let before = (self.implicit, self.deferred);
        self.implicit |= implicit;
        self.deferred |= deferred;
        visit(self);
        (self.implicit, self.deferred) = before;
    }
}

impl<'pr> Visit<'pr> for Sites<'_> {
    fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}

    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let mailer = node.superclass().and_then(|s| constant_path_of(&s)).map(|p| p.join("::")).is_some_and(|p| {
            let p = p.trim_start_matches("::");
            p == BASE || self.mailers.iter().any(|m| m == p || m.ends_with(&format!("::{p}")))
        });
        self.within(mailer, false, |s| ruby_prism::visit_class_node(s, node));
    }

    fn visit_call_operator_write_node(&mut self, node: &ruby_prism::CallOperatorWriteNode<'pr>) {
        if let Some(s) = Self::setting(node.receiver(), constant_id_str(&node.read_name())) {
            self.push(&node.as_node(), Some((s, None)), true);
        }
        ruby_prism::visit_call_operator_write_node(self, node);
    }

    fn visit_call_or_write_node(&mut self, node: &ruby_prism::CallOrWriteNode<'pr>) {
        if let Some(s) = Self::setting(node.receiver(), constant_id_str(&node.read_name())) {
            self.push(&node.as_node(), Some((s, None)), true);
        }
        ruby_prism::visit_call_or_write_node(self, node);
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let name = constant_id_str(&node.name()).to_string();
        let receiver = node.receiver();
        let path = receiver.as_ref().and_then(constant_path_of).map(|p| p.join("::").trim_start_matches("::").to_string());
        let arguments: Vec<Node<'pr>> = node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let on_mailer = path.as_deref().is_some_and(|p| p == BASE || p == "Mail" || self.mailers.contains(p));
        let on_self = receiver.is_none() || receiver.as_ref().is_some_and(|r| r.as_self_node().is_some());
        if path.as_deref() == Some(BASE) && !self.deferred {
            self.loads_base.get_or_insert(node.location().start_offset() as u32);
        }
        // Not a constant receiver that is no mailer: `EventBus.register_observer` is the app's own.
        let ours = |s: &Self| on_mailer || (on_self && s.implicit) || (s.boot && !on_self && path.is_none());
        if registers(&name) && ours(self) {
            self.push(&node.as_node(), None, false);
        } else if matches!(name.as_str(), "send" | "public_send" | "__send__" | "method")
            && arguments.first().and_then(symbol_value).is_some_and(|m| registers(&m))
            && ours(self)
        {
            self.push(&node.as_node(), None, true);
        } else if receiver.as_ref().and_then(|r| r.as_call_node()).is_some_and(|c| constant_id_str(&c.name()) == "action_mailer")
            && let Some(s) = SETTINGS.iter().map(|(s, _)| *s).find(|s| arguments.iter().any(|a| names_key(a, s)))
        {
            self.push(&node.as_node(), Some((s, None)), true);
        } else if let Some(s) = Self::setting(node.receiver(), name.trim_end_matches('=')) {
            let value = arguments.first().filter(|_| name.ends_with('=')).and_then(|v| {
                super::prism::scope(|| super::survey::without_recording(|| super::expr::ingest_expr(v, self.file))).0.ok()
            });
            let odd = value.is_none();
            self.push(&node.as_node(), Some((s, value)), odd);
        }
        let on_load = name == "on_load" && path.as_deref() == Some("ActiveSupport");
        let mailer_hook = on_load && arguments.first().and_then(symbol_value).as_deref() == Some("action_mailer");
        let later = on_load || matches!(name.as_str(), "after_initialize" | "to_prepare");
        self.within(mailer_hook, later, |s| ruby_prism::visit_call_node(s, node));
    }
}

/// Whether an argument is the setting's name (`action_mailer[:interceptors] =`, `send(:interceptors=, …)`) or a Hash of it.
fn names_key(arg: &Node<'_>, setting: &str) -> bool {
    let text = |n: &Node<'_>| {
        symbol_value(n).or_else(|| n.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()))
    };
    let pairs = arg.as_hash_node().map(|h| h.elements()).or_else(|| arg.as_keyword_hash_node().map(|h| h.elements()));
    text(arg).is_some_and(|t| t.trim_end_matches('=') == setting)
        || pairs.is_some_and(|p| p.iter().filter_map(|e| e.as_assoc_node()).any(|a| text(&a.key()).as_deref() == Some(setting)))
}

/// The boot files `config/` holds, in the order Rails loads them, with whether each only boots the app, and is an initializer.
fn boot_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path, path_gems: &[std::path::PathBuf]) -> Vec<(std::path::PathBuf, bool, bool)> {
    let mut out = vec![(dir.join("config/application.rb"), true, false), (dir.join("config/environment.rb"), true, false)];
    let mut folder = |path: std::path::PathBuf, boot: bool, initializer: bool| {
        if vfs.is_dir(&path) {
            out.extend(super::app::read_rb_files(vfs, &path).unwrap_or_default().into_iter().map(|p| (p, boot, initializer)));
        }
    };
    folder(dir.join("config/environments"), true, false);
    for gem in path_gems {
        folder(gem.join("lib"), false, false);
        folder(gem.join("config/initializers"), true, true);
    }
    folder(dir.join("config/initializers"), true, true);
    out
}

/// Reads every registration of the app (see the module doc).
pub(super) fn carry<V: Vfs + ?Sized>(vfs: &V, dir: &Path, path_gems: &[std::path::PathBuf], app: &mut App) {
    let mailers: HashSet<String> = crate::lower::mailer_class_side::mailer_names(app).into_iter().collect();
    let defined: HashSet<String> = app
        .library_classes
        .iter()
        .map(|c| c.name.0.as_str())
        .chain(app.models.iter().map(|m| m.name.0.as_str()))
        .chain(app.controllers.iter().map(|c| c.name.0.as_str()))
        .map(|n| n.trim_start_matches("::").to_string())
        .collect();
    let names = Names { defined: &defined, mailers: &mailers };
    let mut hooks = MailHooks::default();
    let mut seen: HashSet<Span> = HashSet::default();

    // A class body's registrations run once the classes load: after the initializers, as a production boot loads them.
    let mut moved: Vec<Expr> = Vec::new();
    for lc in app.library_classes.iter_mut() {
        let name = lc.name.0.as_str().to_string();
        let mailer = mailers.contains(&name);
        lc.retain_calls_mut(|call| {
            if !only_registers(call, mailer, &mailers) {
                return true;
            }
            let mut call = call.clone();
            canonical(&mut call, Some(&name), mailer, &names, &mut hooks, &mut seen);
            moved.push(call);
            false
        });
        for m in lc.methods_mut() {
            let implicit = mailer && m.receiver == MethodReceiver::Class;
            // A method's `self` is the class only on the class side.
            let owner = Some(name.as_str());
            unwrap_load_hooks(&mut m.body, &mailers);
            canonical(&mut m.body, owner, implicit, &names, &mut hooks, &mut seen);
        }
    }
    app.boot_program.extend(moved);
    for stmt in app.boot_program.iter_mut() {
        unwrap_load_hooks(stmt, &mailers);
    }
    crate::lower::for_each_emit_body(app, &mut |body| canonical(body, None, false, &names, &mut hooks, &mut seen));

    // An app with no mailer has a `deliver_now!` of its own.
    hooks.bang &= !mailers.is_empty();
    let mut read: HashSet<(crate::span::FileId, u32)> = seen.iter().filter(|s| s.file.0 != 0).map(|s| (s.file, s.start)).collect();
    let mut sites: Vec<Site> = Vec::new();
    let mut settings: Vec<(Site, bool)> = Vec::new();
    let mut scanned: HashSet<String> = HashSet::default();
    let mut base_loaded = false;
    let ids: crate::det::HashMap<String, crate::span::FileId> =
        app.sources.iter().enumerate().map(|(i, s)| (s.path.clone(), crate::span::FileId(i as u32 + 1))).collect();
    let mut scan = |file: &str, bytes: &[u8], boot: bool, initializer: bool| {
        let text = String::from_utf8_lossy(bytes);
        let mentions = ["register_interceptor", "register_observer", "action_mailer", BASE].iter().any(|w| text.contains(w));
        if !mentions || !scanned.insert(file.to_string()) {
            return;
        }
        let parsed = super::prism::parse_silent(bytes);
        // Not `sources::file_id`: the registry is drained into the app by now.
        let id = ids.get(file).copied().unwrap_or(crate::span::FileId(0));
        let mut v = Sites { file, id, text: &text, boot, implicit: false, mailers: &mailers, out: Vec::new(), loads_base: None, deferred: false };
        v.visit(&parsed.node());
        let loads = v.loads_base;
        for site in v.out {
            if site.setting.is_some() {
                let late = initializer && (base_loaded || loads.is_some_and(|at| at < site.span.start));
                settings.push((site, late));
            } else {
                sites.push(site);
            }
        }
        base_loaded |= initializer && loads.is_some();
    };
    for (path, boot, initializer) in boot_files(vfs, dir, path_gems) {
        if let Ok(bytes) = vfs.read(&path) {
            scan(&path.display().to_string(), &bytes, boot, initializer);
        }
    }
    // Not a test's support files: they run in no program that sends a mail.
    let tested = |path: &str| {
        let own = path.strip_prefix(&*dir.display().to_string()).unwrap_or(path).trim_start_matches('/');
        own.starts_with("test/") || own.starts_with("spec/")
    };
    let sources: Vec<SourceFile> = app.sources.iter().filter(|s| s.path.ends_with(".rb") && !tested(&s.path)).cloned().collect();
    for source in &sources {
        scan(&source.path, source.text.as_bytes(), false, false);
    }

    for (setting, register) in SETTINGS {
        let mine: Vec<&(Site, bool)> = settings.iter().filter(|(s, _)| s.setting.as_ref().is_some_and(|(n, _)| n == setting)).collect();
        if mine.is_empty() {
            continue;
        }
        let mut found = Vec::new();
        let mut refused = false;
        for (site, late) in &mine {
            let why = match site.setting.as_ref().and_then(|(_, v)| v.as_ref()) {
                _ if *late => Err("ActionMailer::Base is loaded by an earlier initializer, so Rails ignores this assignment; register the class on ActionMailer::Base instead".to_string()),
                Some(value) => listed(value, &names, &mut found).map(|_| ()),
                None => Err("only an assignment of a list of class names is carried".to_string()),
            };
            if let Err(why) = why {
                refused = true;
                hooks.refusals.push(refusal(site.span, format!("`config.action_mailer.{setting}`: {why}{}", site.at)));
            }
        }
        if refused {
            continue;
        }
        let assigned = name_lifted_lists(app, setting, &names);
        if assigned != mine.len() {
            for (site, _) in &mine {
                hooks.refusals.push(refusal(site.span, format!("`config.action_mailer.{setting}` is assigned where the emitted program does not read it{}", site.at)));
            }
            continue;
        }
        let list = if *setting == "observers" { &mut hooks.observers } else { &mut hooks.interceptors };
        found.into_iter().for_each(|name| add(list, name));
        hooks.sites.extend(mine.iter().map(|(s, _)| s.span));
        let text = format!("{BASE}.{register}(Rails.application.action_mailer_{setting})\n");
        if let Ok(statement) = crate::runtime_src::parse_methods(&format!("def __hook\n{text}end\n")) {
            app.boot_program.splice(0..0, statement.into_iter().map(|m| m.body));
        }
    }
    // Not reported twice: an argument refused above has its own reason.
    read.extend(hooks.refusals.iter().map(|d| (d.span.file, d.span.start)));
    let refused: Vec<Span> = hooks.refusals.iter().map(|d| d.span).collect();
    for site in sites {
        let covers = |s: &Span| s.file == site.span.file && s.start >= site.span.start && s.end <= site.span.end;
        if site.odd || (!read.contains(&(site.span.file, site.span.start)) && !refused.iter().any(covers)) {
            hooks.refusals.push(refusal(
                site.span,
                format!("this registration is not read, and without it a mail is sent unchanged and unobserved: write it as a statement of an initializer, under conditions that read no local{}", site.at),
            ));
        }
    }
    app.mail_hooks = hooks;
}

/// Turns each list the lifted `Rails.application.action_mailer_<setting>` assigns into class names; answers how many.
fn name_lifted_lists(app: &mut App, setting: &str, names: &Names<'_>) -> usize {
    fn walk(e: &mut Expr, names: &Names<'_>, count: &mut usize) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &mut *e.node
            && name.as_str() == "__value"
            && !matches!(&*value.node, ExprNode::Var { .. })
            && !matches!(&*value.node, ExprNode::Send { method, .. } if method.as_str().contains("__from_"))
        {
            if let Ok(list) = listed(value, names, &mut Vec::new()) {
                *value = list;
                *count += 1;
            }
            return;
        }
        e.node.for_each_child_mut(&mut |c| walk(c, names, count));
    }
    let mut count = 0;
    let prefix = format!("action_mailer_{setting}__from_");
    for m in app.rails_application.iter_mut().flat_map(|a| a.methods_mut()).filter(|m| m.name.as_str().starts_with(&prefix)) {
        walk(&mut m.body, names, &mut count);
    }
    count
}

/// The Ruby family's half: the registered classes by name, and the methods that call the one of a name.
pub(crate) fn expand(app: &mut App) {
    if !app.mail_hooks.wanted() {
        return;
    }
    crate::lower::for_each_emit_body(app, &mut by_name);
    let hooks = app.mail_hooks.clone();
    // Not the registered classes alone: one may inherit the method, or take it from a module.
    for m in app.library_classes.iter_mut().flat_map(|lc| lc.methods_mut()).filter(|m| hears(m)) {
        if let Some(param) = m.params.first().map(|p| p.name.clone()) {
            on_the_message(&mut m.body, &param);
        }
    }
    let arms = |classes: &[String], hook: &str, what: &str| {
        let mut out = String::new();
        for name in classes {
            out.push_str(&format!("    when {name:?}\n      ::{name}.{hook}(mail)\n"));
        }
        let absent = format!("raise ArgumentError, \"no mail {what} #{{name}}\"\n");
        if out.is_empty() { format!("    {absent}") } else { format!("    case name\n{out}    else\n      {absent}    end\n    nil\n") }
    };
    let text = format!(
        "class Generated\n  def __intercept(name, mail)\n{}  end\n  def __observe(name, mail)\n{}  end\nend\n",
        arms(&hooks.interceptors, "delivering_email", "interceptor"),
        arms(&hooks.observers, "delivered_email", "observer"),
    );
    let Ok(generated) = super::prism::scope(|| super::library_class::ingest_library_classes(text.as_bytes(), "<mail_hooks>")).0 else {
        return;
    };
    let methods: Vec<_> = generated.into_iter().flat_map(|c| c.into_methods()).collect();
    let mailers = crate::lower::mailer_class_side::mailer_names(app);
    for lc in app.library_classes.iter_mut() {
        let root = !lc.parent.as_ref().is_some_and(|p| mailers.contains(p.0.as_str().trim_start_matches("::")));
        if !root || !mailers.contains(lc.name.0.as_str()) {
            continue;
        }
        for method in &methods {
            let mut own = method.clone();
            own.enclosing_class = Some(lc.name.0.clone());
            lc.add_method(own);
        }
    }
}

/// `ActionMailer::Base.register_interceptor(X)` as the runtime takes it, `register_interceptor("X")`.
fn by_name(e: &mut Expr) {
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &mut *e.node
        && SINGULAR.contains(&method.as_str())
        && matches!(&*recv.node, ExprNode::Const { path } if joined(path) == BASE)
        && let [arg] = args.as_mut_slice()
        && let ExprNode::Const { path } = &*arg.node
    {
        *arg = string(arg.span, &joined(path));
        return;
    }
    e.node.for_each_child_mut(&mut by_name);
}

/// What Mail's own classes answer inside an interceptor and the runtime's plain values do not: `message.to << "a@b"`
/// changes the mail (its other Array methods do not), and `message.body.decoded` is the body.
fn on_the_message(e: &mut Expr, param: &Symbol) {
    e.node.for_each_child_mut(&mut |c| on_the_message(c, param));
    let on_param = |e: &Expr, wanted: &[&str]| match &*e.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() && wanted.contains(&method.as_str()) && matches!(&*r.node, ExprNode::Var { name, .. } if name == param) =>
        {
            Some((r.clone(), method.as_str().to_string()))
        }
        _ => None,
    };
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else { return };
    if method.as_str() == "<<"
        && let [value] = args.as_slice()
        && let Some((mail, field)) = on_param(recv, &["to", "cc", "bcc", "from", "reply_to"])
    {
        let node = ExprNode::Send {
            recv: Some(mail),
            method: Symbol::from("__append_address"),
            args: vec![string(e.span, &field), value.clone()],
            block: None,
            parenthesized: true,
        };
        *e = Expr::new(e.span, node);
    } else if matches!(method.as_str(), "decoded" | "raw_source") && args.is_empty() && on_param(recv, &["body"]).is_some() {
        *e = recv.clone();
    }
}

/// On a target with no mailer runtime to run them, each registration is an error.
pub(crate) fn refuse(app: &App, target: &str) -> Vec<Diagnostic> {
    app.mail_hooks
        .sites
        .iter()
        .map(|span| {
            Diagnostic::unsupported(
                *span,
                Some(Symbol::from(target)),
                CONSTRUCT,
                "only the Ruby targets run a mail's interceptors and observers; here it would be sent unchanged and unobserved",
            )
        })
        .collect()
}
