//! activerecord-import's `Model.import` / `import!` (`runtime/gems/activerecord_import/activerecord_import.rb`).
//!
//! The runtime needs three things only the lowering knows: how a save writes each column, which columns are generated,
//! and which checks of `validate` query. This pass marks the models an app imports (their STI relatives too), so the
//! model lowering adds them there alone; a model nothing imports gets nothing.

use crate::app::App;
use crate::det::HashSet;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

pub const GEM: &str = "activerecord-import";
pub const RESULT: &str = "ActiveRecord::Import::Result";
pub const METHODS: &[&str] = &["import", "import!", "bulk_import", "bulk_import!"];

const OPTIONS: &[&str] = &[
    "validate", "validate_uniqueness", "raise_error", "all_or_none", "timestamps", "batch_size", "on_duplicate_key_update",
    "on_duplicate_key_ignore", "ignore",
];

pub fn locked(app: &App) -> bool {
    app.gem_lock.as_ref().is_some_and(|lock| lock.has(GEM))
}

/// The gem's own entry in a model's class methods.
pub fn is_seed(name: &Symbol, ty: &Ty) -> bool {
    METHODS.contains(&name.as_str()) && matches!(ty, Ty::Class { id, .. } if id.0.as_str() == RESULT)
}

fn named(expr: &Expr) -> bool {
    matches!((&*expr.node, &expr.ty), (ExprNode::Send { method, .. }, Some(ty)) if is_seed(method, ty))
}

/// Which calls are the gem's: one the analyzer typed with its Result, and not to an `import` the app wrote, which may
/// answer that Result too (a wrapper with options of its own).
struct Calls<'a>(crate::analyze::SourceMethodIndex<'a>);

impl Calls<'_> {
    fn model(expr: &Expr, owner: Option<&ClassId>) -> Option<ClassId> {
        let ExprNode::Send { recv, .. } = &*expr.node else { return None };
        match recv.as_ref().map(|r| (&*r.node, &r.ty)) {
            None | Some((ExprNode::SelfRef, _)) => owner.cloned(),
            Some((_, Some(Ty::Class { id, .. }))) => Some(id.clone()),
            _ => None,
        }
    }

    fn is_gems(&self, expr: &Expr, owner: Option<&ClassId>) -> bool {
        let ExprNode::Send { method, .. } = &*expr.node else { return false };
        named(expr) && !Self::model(expr, owner).is_some_and(|id| self.0.class_method(&id, method.as_str()))
    }
}

/// Every emitted body, with the class it belongs to where one does.
fn bodies(app: &App, f: &mut impl FnMut(Option<&ClassId>, &Expr)) {
    super::for_each_owned_hook_body_ref(app, f);
    super::for_each_view_and_test_body_ref(app, &mut |body| f(None, body));
    super::for_each_non_forwarding_body_ref(app, &mut |body| f(None, body));
}

/// The gem's calls, each with its enclosing class.
fn each_call(app: &App, f: &mut impl FnMut(&Expr, Option<&ClassId>)) {
    let calls = Calls(crate::analyze::SourceMethodIndex::new(app));
    bodies(app, &mut |owner, body| {
        walk(body, &mut |e| {
            if calls.is_gems(e, owner) {
                f(e, owner);
            }
        })
    });
}

/// Each call no strict target carries.
pub fn spans(app: &App) -> Vec<crate::span::Span> {
    let mut out = Vec::new();
    if locked(app) {
        each_call(app, &mut |e, _| out.push(e.span));
    }
    out
}

/// Whether the app calls it at all: the runtime file rides the tree only then.
pub fn called(app: &App) -> bool {
    app.models.iter().any(|m| m.imported_by_gem)
}

pub fn mark_imported_models(app: &mut App) {
    if !locked(app) {
        return;
    }
    let mut braced: HashSet<crate::span::Span> = HashSet::default();
    let mut receivers: HashSet<ClassId> = HashSet::default();
    let mut unknown = false;
    each_call(app, &mut |e, owner| {
        braced.insert(e.span);
        match Calls::model(e, owner) {
            Some(id) => {
                receivers.insert(id);
            }
            None => unknown = true,
        }
    });
    super::for_each_emit_body(app, &mut |body| options_as_keywords(body, &braced));
    if receivers.is_empty() && !unknown {
        return;
    }
    // A receiver that names no model (`klass.import`, a concern's bare `import`) may be any.
    let known: HashSet<ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    let all = unknown || receivers.iter().any(|r| !known.contains(r));
    loop {
        let before = receivers.len();
        for m in &app.models {
            let Some(parent) = m.parent.as_ref().filter(|p| known.contains(p)) else { continue };
            if receivers.contains(parent) {
                receivers.insert(m.name.clone());
            } else if receivers.contains(&m.name) {
                receivers.insert(parent.clone());
            }
        }
        if receivers.len() == before {
            break;
        }
    }
    for m in &mut app.models {
        m.imported_by_gem = all || receivers.contains(&m.name);
    }
}

/// The forms the runtime does not carry, each reported where it is written.
pub fn refusals(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if !locked(app) {
        return out;
    }
    // Only a scope of literals is known here; the gem writes what any scope sets into rows that leave it out.
    let scoped: HashSet<ClassId> = app
        .models
        .iter()
        .filter(|m| super::default_scope::default_scope(m).is_some() && super::default_scope::static_default_scope(m).is_none())
        .map(|m| m.name.clone())
        .collect();
    each_call(app, &mut |e, owner| {
        if let Some(why) = refusal(e).or_else(|| scope_refusal(e, owner, &scoped)) {
            out.push(Diagnostic::unsupported(e.span, None, GEM, why));
        }
    });
    out
}

fn scope_refusal(call: &Expr, owner: Option<&ClassId>, scoped: &HashSet<ClassId>) -> Option<String> {
    let ExprNode::Send { method, args, .. } = &*call.node else { return None };
    let id = Calls::model(call, owner)?;
    let rows = args.iter().filter(|a| !matches!(&*a.node, ExprNode::Hash { .. })).last()?;
    let Some(Ty::Array { elem }) = &rows.ty else { return None };
    (scoped.contains(&id) && matches!(&**elem, Ty::Hash { .. } | Ty::Record { .. } | Ty::Array { .. }))
        .then(|| format!("`{}` given hashes or rows of a model with a computed `default_scope` is not modeled", method.as_str()))
}

fn refusal(call: &Expr) -> Option<String> {
    let ExprNode::Send { method, args, block, .. } = &*call.node else { return None };
    let positional = |e: &Expr| !matches!(&*e.node, ExprNode::Hash { kwargs: true, .. });
    if block.is_some() || args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) {
        return Some(format!("`{}` given a splat or a block is not modeled", method.as_str()));
    }
    for arg in args {
        // The mark too: forwarding has put a splat's value in its place.
        let erased = arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 && !matches!(&*arg.node, ExprNode::Hash { .. });
        if erased || matches!(&*arg.node, ExprNode::KeywordSplat { .. }) {
            return Some(format!("`{}` given options whose names are not written out is not modeled", method.as_str()));
        }
        let ExprNode::Hash { entries, .. } = &*arg.node else {
            // An options Hash built elsewhere: the gem reads the last argument, whichever Hash it is.
            if positional(arg) && matches!(&arg.ty, Some(Ty::Hash { .. } | Ty::Record { .. })) {
                return Some(format!("`{}` given its options in a variable is not modeled; write them in the call", method.as_str()));
            }
            continue;
        };
        for (key, _) in entries {
            match &*key.node {
                ExprNode::Lit { value: Literal::Sym { value } } if OPTIONS.contains(&value.as_str()) => {}
                ExprNode::Lit { value: Literal::Sym { value } } => {
                    return Some(format!("`{}`'s `{}:` option is not modeled", method.as_str(), value.as_str()));
                }
                _ => return Some(format!("`{}` given options whose names are not written out is not modeled", method.as_str())),
            }
        }
    }
    None
}

fn walk(e: &Expr, f: &mut impl FnMut(&Expr)) {
    f(e);
    e.node.for_each_child(&mut |c| walk(c, f));
}

/// `import(records, { validate: false })`: the gem reads a trailing Hash, braces or not; the runtime takes keywords.
fn options_as_keywords(e: &mut Expr, calls: &HashSet<crate::span::Span>) {
    e.node.for_each_child_mut(&mut |c| options_as_keywords(c, calls));
    if !named(e) || !calls.contains(&e.span) {
        return;
    }
    if let ExprNode::Send { args, .. } = &mut *e.node
        && let Some(last) = args.last_mut()
        && let ExprNode::Hash { kwargs, .. } = &mut *last.node
    {
        *kwargs = true;
    }
}
